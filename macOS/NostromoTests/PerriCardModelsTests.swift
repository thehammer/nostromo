import XCTest

// What Perri's two cards say, as pure models (`PerriRunCardModel`, `PerriDecisionCardModel`,
// `PerriDecisionsOrder`; no AppKit). The words are the product: a person decides from them, so each is pinned
// exactly, and a line appears EXACTLY when it is written to (confidence only when not high, the incomplete line only
// when something was not checked, auto mode's reason only on an open decision).
//
// Harness notes. The host name is a parameter ("kobe"). Times are 12-hour lowercase in the model's own cardZone: every
// model here is given one explicit cardZone (UTC-6) and instants built in it, so the machine's cardZone and the date
// never matter.

// MARK: - Builders

private let cardZone = TimeZone(secondsFromGMT: -6 * 3600)!

/// 2026-12-01 at `hour:minute` in `tz`.
private func instant(_ hour: Int, _ minute: Int, in tz: TimeZone = cardZone) -> Date {
    var calendar = Calendar(identifier: .gregorian)
    calendar.timeZone = tz
    return calendar.date(from: DateComponents(year: 2026, month: 12, day: 1, hour: hour, minute: minute))!
}

private func ms(_ hour: Int, _ minute: Int, in tz: TimeZone = cardZone) -> Int64 {
    Int64(instant(hour, minute, in: tz).timeIntervalSince1970 * 1000)
}

private let macActor = PerriActorWire(kind: .mac, name: "sample-mac")
private let phone = PerriActorWire(kind: .device, name: "Sample iPhone")
private let autoActor = PerriActorWire(kind: .auto, name: "sample-mac")
private let githubActor = PerriActorWire(kind: .github, name: "sample-mac")

private func runWire(_ state: PerriRunState, failure: PerriRunFailure? = nil, stop: PerriStopDetail? = nil,
                 by: PerriActorWire = macActor, startedAt: Int64 = ms(7, 12), updatedAt: Int64 = ms(7, 30),
                 endedAt: Int64? = nil, total: Int = 27, reviewed: Int = 6, decided: Int = 21, left: Int = 6,
                 waiting: Int = 0) -> PerriRunWire {
    PerriRunWire(runId: "run-1", state: state, failure: failure, stopDetail: stop, startedBy: by, startedAtMs: startedAt,
                 updatedAtMs: updatedAt, endedAtMs: endedAt, total: total, reviewed: reviewed, decided: decided,
                 leftForHost: left, waiting: waiting)
}

private func runModel(_ run: PerriRunWire?, waiting: Int = 27, notice: PerriRunCardModel.StartNotice? = nil,
                      connected: Bool = true, verified: Bool = true, in tz: TimeZone = cardZone) -> PerriRunCardModel {
    PerriRunCardModel(run: run, host: "kobe", queueWaiting: waiting, startNotice: notice, connected: connected,
                      operatorVerified: verified, timeZone: tz)
}

private func pr(_ repo: String = "sample-org/sample-app", _ number: Int = 6463, title: String = "Fix referral status filter",
                author: String = "sample-author", lines: Int? = 418, ci: CiState = .success,
                head: String = "") -> PerriDecisionPrWire {
    PerriDecisionPrWire(repo: repo, number: number, headSha: head, title: title, author: author, changedLines: lines, ci: ci)
}

private let sampleHead = "1a2b3c4d5e6f7a8b9c0d1a2b3c4d5e6f7a8b9c0d"

private func decision(_ id: String = "d1", kind: PerriDecisionKind = .single, prs: [PerriDecisionPrWire]? = nil,
                      recommendation: PerriRecommendation = .approve, confidence: PerriConfidence = .high,
                      checksIncomplete: Bool = false, deniedCommands: Int = 0, autoSkip: PerriAutoSkip? = nil,
                      counts: PerriDecisionCountsWire = PerriDecisionCountsWire(), reasoning: String = "",
                      reasoningRedacted: Bool = false, draft: PerriDraftWire? = nil, batchLabel: PerriBatchLabel? = nil,
                      state: PerriDecisionState = .open, answered: PerriAnsweredWire? = nil,
                      outcome: PerriOutcomeWire? = nil, answers: [PerriAnswer] = [.approve, .leave]) -> PerriDecisionWire {
    PerriDecisionWire(id: id, kind: kind, prs: prs ?? [pr()], recommendation: recommendation, confidence: confidence,
                      checksIncomplete: checksIncomplete, deniedCommands: deniedCommands, autoSkip: autoSkip,
                      counts: counts, reasoning: reasoning, reasoningRedacted: reasoningRedacted, draft: draft,
                      batchLabel: batchLabel, state: state, answered: answered, outcome: outcome, answers: answers)
}

private func batch(_ count: Int, label: PerriBatchLabel? = .dependencyBumps, answers: [PerriAnswer] = [.approve, .leave],
                   state: PerriDecisionState = .open) -> PerriDecisionWire {
    let members = (0 ..< count).map { pr("sample-org/sample-app", 7000 + $0, title: "Bump package \($0)") }
    return decision("batch", kind: .batch, prs: members, batchLabel: label, state: state, answers: answers)
}

private func answered(_ by: PerriActorWire, _ answer: PerriAnswer, at: Date? = instant(7, 42)) -> PerriAnsweredWire {
    PerriAnsweredWire(by: by, answer: answer, at: at)
}

private func model(_ d: PerriDecisionWire, last: PerriAnswerResult? = nil, sending: Bool = false,
                   in tz: TimeZone = cardZone) -> PerriDecisionCardModel {
    PerriDecisionCardModel(decision: d, host: "kobe", lastResult: last, isSending: sending, timeZone: tz)
}

private func status(_ d: PerriDecisionWire, last: PerriAnswerResult? = nil, sending: Bool = false) -> String? {
    model(d, last: last, sending: sending).statusLine
}

private func goldenDecisions() throws -> [String: PerriDecisionWire] {
    let reply = try XCTUnwrap(try PerriGoldenFiles.frames(at: "tests/fixtures/perri_decisions/server-perri-decisions.json")["reply"])
    let msg = NostromodClient(socketPath: "/dev/null")
        .decode(type_: "perri_decisions", json: reply, raw: try PerriGoldenFiles.raw(reply))
    guard case .perriDecisions(let frame) = msg else {
        XCTFail("the reply golden must decode to .perriDecisions")
        return [:]
    }
    return Dictionary(uniqueKeysWithValues: frame.decisions.map { ($0.id, $0) })
}

// MARK: - The run card

final class PerriRunCardModelTests: XCTestCase {

    func testTheButtonsAreNamedStartReviewAndStopReview() {
        XCTAssertEqual(PerriRunCardModel.startTitle, "Start review")
        XCTAssertEqual(PerriRunCardModel.stopTitle, "Stop review")
    }

    // MARK: No run

    func testWithNoRunItSaysHowManyPRsWaitAndOffersStart() {
        let m = runModel(nil, waiting: 27)
        XCTAssertEqual(m.headline, "Perri on kobe · 27 PRs waiting")
        XCTAssertNil(m.detail)
        XCTAssertNil(m.progress)
        XCTAssertTrue(m.showsStart)
        XCTAssertFalse(m.showsStop)
        XCTAssertNil(m.notice)
    }

    func testOnePRWaitingIsSingular() {
        XCTAssertEqual(runModel(nil, waiting: 1).headline, "Perri on kobe · 1 PR waiting")
    }

    func testWithNothingWaitingItSaysSoAndOffersNoStart() {
        let m = runModel(nil, waiting: 0)
        XCTAssertEqual(m.headline, "Perri on kobe · Nothing waiting")
        XCTAssertNil(m.detail)
        XCTAssertFalse(m.showsStart)
        XCTAssertFalse(m.showsStop)
        XCTAssertNil(m.progress)
    }

    func testAnEndedRunWithNothingWaitingSaysSoKeepsWhatItDidAndOffersNoStart() {
        let cases: [(PerriRunWire, String)] = [
            (runWire(.done, endedAt: ms(7, 42), decided: 21, left: 6, waiting: 0),
             "Last review: Done · 21 decided, 6 left for kobe · 7:42 am"),
            (runWire(.failed, failure: .githubUnreachable, endedAt: ms(7, 42)),
             "Last review failed: GitHub is not reachable from kobe · 7:42 am"),
        ]
        for (run, detail) in cases {
            let m = runModel(run, waiting: 0)
            XCTAssertEqual(m.headline, "Perri on kobe · Nothing waiting", detail)
            XCTAssertEqual(m.detail, detail)
            XCTAssertFalse(m.showsStart, detail)
            XCTAssertFalse(m.showsStop, detail)
        }
    }

    func testWithNothingWaitingAnUnverifiedBuildOffersNoStartEither() {
        for run in [nil, runWire(.done, endedAt: ms(7, 42))] {
            let m = runModel(run, waiting: 0, verified: false)
            XCTAssertEqual(m.headline, "Perri on kobe · Nothing waiting")
            XCTAssertFalse(m.showsStart)
        }
    }

    func testWithNothingWaitingAnUnknownRunStateReadsAsItDidBefore() {
        let m = runModel(runWire(.unknown, endedAt: ms(7, 42)), waiting: 0)
        XCTAssertEqual(m.headline, "Unknown state on kobe")
        XCTAssertTrue(m.showsStart)
        XCTAssertFalse(m.startEnabled)
    }

    // MARK: A run that ended

    func testADoneRunSaysWhatItDecidedAndWhatItLeftForTheHostAndWhen() {
        let m = runModel(runWire(.done, endedAt: ms(7, 42), decided: 21, left: 6, waiting: 0), waiting: 27)
        XCTAssertEqual(m.headline, "Perri on kobe · 27 PRs waiting")
        XCTAssertEqual(m.detail, "Last review: Done · 21 decided, 6 left for kobe · 7:42 am")
        XCTAssertTrue(m.showsStart)
        XCTAssertFalse(m.showsStop)
        XCTAssertNil(m.progress)
    }

    func testADoneRunWithDecisionsStillWaitingSaysSoBeforeTheTime() {
        let m = runModel(runWire(.done, endedAt: ms(7, 42), decided: 21, left: 6, waiting: 3))
        XCTAssertEqual(m.detail, "Last review: Done · 21 decided, 6 left for kobe · 3 waiting · 7:42 am")
    }

    func testTheTimeIsWhenItEndedElseWhenItWasLastUpdated() {
        let m = runModel(runWire(.done, updatedAt: ms(9, 5), endedAt: nil))
        XCTAssertEqual(m.detail, "Last review: Done · 21 decided, 6 left for kobe · 9:05 am")
        let both = runModel(runWire(.done, updatedAt: ms(9, 5), endedAt: ms(8, 1)))
        XCTAssertEqual(both.detail, "Last review: Done · 21 decided, 6 left for kobe · 8:01 am")
    }

    func testTimesAreTwelveHourLowercaseWithTheMidnightAndNoonEdges() {
        let cases: [(Int, Int, String)] = [
            (0, 5, "12:05 am"), (7, 42, "7:42 am"), (11, 59, "11:59 am"), (12, 0, "12:00 pm"),
            (13, 5, "1:05 pm"), (19, 42, "7:42 pm"), (23, 59, "11:59 pm"),
        ]
        for (h, min, text) in cases {
            let m = runModel(runWire(.done, endedAt: ms(h, min)))
            XCTAssertEqual(m.detail, "Last review: Done · 21 decided, 6 left for kobe · \(text)", "\(h):\(min)")
        }
    }

    func testTheTimeIsInTheModelsOwnZone() {
        let utc = TimeZone(secondsFromGMT: 0)!
        let ended = ms(7, 42, in: cardZone)   // 13:42 UTC
        XCTAssertEqual(runModel(runWire(.done, endedAt: ended), in: cardZone).detail,
                       "Last review: Done · 21 decided, 6 left for kobe · 7:42 am")
        XCTAssertEqual(runModel(runWire(.done, endedAt: ended), in: utc).detail,
                       "Last review: Done · 21 decided, 6 left for kobe · 1:42 pm")
    }

    // MARK: Failures

    func testEachFailureIsInWordsAndStartIsOffered() {
        let cases: [(PerriRunFailure, String)] = [
            (.githubUnreachable, "GitHub is not reachable from kobe"),
            (.claudeUnavailable, "Claude is not available on kobe"),
            (.perriDisabled, "Perri is not set up on kobe"),
            (.perriStopped, "Perri stopped unexpectedly"),
            (.unknown, "reason not known"),
        ]
        for (failure, words) in cases {
            let m = runModel(runWire(.failed, failure: failure, endedAt: ms(7, 42)))
            XCTAssertEqual(m.detail, "Last review failed: \(words) · 7:42 am", "\(failure)")
            XCTAssertEqual(m.headline, "Perri on kobe · 27 PRs waiting", "\(failure)")
            XCTAssertTrue(m.showsStart, "\(failure)")
            XCTAssertFalse(m.showsStop, "\(failure)")
            XCTAssertNil(m.progress, "\(failure)")
        }
    }

    func testPerriStoppedSaysWhyWhenTheDaemonSaysWhy() {
        let cases: [(PerriStopDetail, String)] = [
            (.sessionDied, "the session ended"),
            (.daemonRestarted, "Nostromo restarted"),
            (.timedOut, "it ran past the time limit"),
            (.spendCap, "it reached the spend limit"),
            (.stoppedOnMac, "stopped on this Mac"),
        ]
        for (detail, words) in cases {
            let m = runModel(runWire(.failed, failure: .perriStopped, stop: detail, endedAt: ms(7, 42)))
            XCTAssertEqual(m.detail, "Last review failed: Perri stopped unexpectedly · \(words) · 7:42 am", "\(detail)")
        }
    }

    func testARunInAStateThisBuildDoesNotKnowSaysSoAndWillNotStartAnotherOverIt() {
        let m = runModel(runWire(.unknown, endedAt: ms(7, 42)))
        XCTAssertEqual(m.headline, "Unknown state on kobe")
        XCTAssertNil(m.detail)
        XCTAssertTrue(m.showsStart)
        XCTAssertFalse(m.startEnabled)
        XCTAssertFalse(m.showsStop)
        XCTAssertNil(m.progress)
    }

    func testStartIsEnabledWhenThereIsNoRunOrTheLastOneEnded() {
        XCTAssertTrue(runModel(nil).startEnabled)
        XCTAssertTrue(runModel(runWire(.done, endedAt: ms(7, 42))).startEnabled)
        XCTAssertTrue(runModel(runWire(.failed, failure: .githubUnreachable, endedAt: ms(7, 42))).startEnabled)
    }

    // MARK: Not connected, and not verified

    func testDisconnectedItSaysNotConnectedAndOffersNothingWhateverItLastKnew() {
        let runs: [PerriRunWire?] = [nil, runWire(.running), runWire(.done, endedAt: ms(7, 42)), runWire(.unknown)]
        for run in runs {
            // A dropped connection is also an unverified one: "Not connected" is what is true.
            for verified in [true, false] {
                let m = runModel(run, connected: false, verified: verified)
                let what = "\(String(describing: run?.state)), verified \(verified)"
                XCTAssertEqual(m.headline, "Perri on kobe · Not connected", what)
                XCTAssertNil(m.detail, what)
                XCTAssertNil(m.progress, what)
                XCTAssertFalse(m.showsStart, what)
                XCTAssertFalse(m.showsStop, what)
            }
        }
    }

    func testABuildTheDaemonHasNotVerifiedSaysWhyItCannotStartOrAnswer() {
        let runs: [PerriRunWire?] = [nil, runWire(.running), runWire(.done, endedAt: ms(7, 42))]
        for run in runs {
            let m = runModel(run, waiting: 27, verified: false)
            let what = String(describing: run?.state)
            XCTAssertEqual(m.headline, "Perri on kobe · 27 PRs waiting", what)
            XCTAssertEqual(m.detail,
                           "This Nostromo build is not verified as the operator, so it cannot start or answer reviews", what)
            XCTAssertTrue(m.showsStart, what)
            XCTAssertFalse(m.startEnabled, what)
            XCTAssertFalse(m.showsStop, what)
            XCTAssertNil(m.progress, what)
        }
    }

    // MARK: A run that is going

    func testAQueuedRunSaysItIsStartingAndOffersStopOnly() {
        let m = runModel(runWire(.queued, startedAt: ms(7, 12)))
        XCTAssertEqual(m.headline, "Starting Perri\u{2026}")
        XCTAssertEqual(m.detail, "Started on this Mac · 7:12 am")
        XCTAssertTrue(m.showsStop)
        XCTAssertFalse(m.showsStart)
        XCTAssertNil(m.progress, "progress is shown only while it runs")
    }

    func testARunningRunSaysHowFarItIsAndShowsProgress() {
        let m = runModel(runWire(.running, total: 27, reviewed: 6, waiting: 0), waiting: 99)
        XCTAssertEqual(m.headline, "Reviewing · 6 of 27")
        XCTAssertEqual(m.detail, "Started on this Mac · 7:12 am")
        XCTAssertEqual(try XCTUnwrap(m.progress), 6.0 / 27.0, accuracy: 0.0001)
        XCTAssertTrue(m.showsStop)
        XCTAssertFalse(m.showsStart)
    }

    func testARunningRunSaysHowManyDecisionsWaitAndOnlyWhenSome() {
        XCTAssertEqual(runModel(runWire(.running, total: 27, reviewed: 6, waiting: 3), waiting: 99).headline,
                       "Reviewing · 6 of 27 · 3 decisions waiting")
        XCTAssertEqual(runModel(runWire(.running, total: 27, reviewed: 6, waiting: 1), waiting: 99).headline,
                       "Reviewing · 6 of 27 · 1 decision waiting")
        XCTAssertEqual(runModel(runWire(.running, total: 27, reviewed: 6, waiting: 0), waiting: 99).headline,
                       "Reviewing · 6 of 27")
    }

    func testProgressIsAFractionFromNothingToAll() {
        XCTAssertEqual(try XCTUnwrap(runModel(runWire(.running, total: 12, reviewed: 0)).progress), 0, accuracy: 0.0001)
        XCTAssertEqual(try XCTUnwrap(runModel(runWire(.running, total: 12, reviewed: 12)).progress), 1, accuracy: 0.0001)
        XCTAssertEqual(try XCTUnwrap(runModel(runWire(.running, total: 0, reviewed: 0)).progress), 0, accuracy: 0.0001,
                       "an empty queue is 0, never a division by zero")
    }

    func testARunStartedFromADeviceSaysWhichDevice() {
        let m = runModel(runWire(.running, by: phone, startedAt: ms(7, 12)))
        XCTAssertEqual(m.detail, "Started from Sample iPhone · 7:12 am")
        let queued = runModel(runWire(.queued, by: phone, startedAt: ms(7, 12)))
        XCTAssertEqual(queued.detail, "Started from Sample iPhone · 7:12 am")
    }

    func testARunStartedByTheMacAutoOrSomethingUnknownSaysThisMac() {
        for actor in [macActor, autoActor, PerriActorWire(kind: .unknown, name: "")] {
            let m = runModel(runWire(.running, by: actor, startedAt: ms(7, 12)))
            XCTAssertEqual(m.detail, "Started on this Mac · 7:12 am", "\(actor.kind)")
        }
    }

    // MARK: The note under the button

    func testWithNothingToSayThereIsNoNote() {
        XCTAssertNil(runModel(nil).notice)
        XCTAssertNil(runModel(runWire(.running)).notice)
    }

    func testAStartThatShouldBeTriedAgainSaysSo() {
        XCTAssertEqual(runModel(nil, notice: .tryAgain).notice, "Could not start: try again")
    }

    func testAStartThatFailedSaysWhyInTheSameWordsAsAFailedRun() {
        let cases: [(PerriRunFailure, String)] = [
            (.githubUnreachable, "GitHub is not reachable from kobe"),
            (.claudeUnavailable, "Claude is not available on kobe"),
            (.perriDisabled, "Perri is not set up on kobe"),
            (.perriStopped, "Perri stopped unexpectedly"),
            (.unknown, "reason not known"),
        ]
        for (failure, words) in cases {
            XCTAssertEqual(runModel(nil, notice: .failed(failure)).notice, "Could not start: \(words)", "\(failure)")
        }
    }
}

// MARK: - A decision card: what it says

final class PerriDecisionCardModelTests: XCTestCase {

    // MARK: The header

    func testASingleDecisionIsNamedByRepoWithoutItsOwnerNumberTitleAndAuthor() {
        let m = model(decision(prs: [pr("sample-org/admin-portal", 6463)]))
        XCTAssertEqual(m.headerLead, "admin-portal #6463")
        XCTAssertEqual(m.headerRest, " · Fix referral status filter · by sample-author")
        XCTAssertEqual(m.headerLine, "admin-portal #6463 · Fix referral status filter · by sample-author")
        XCTAssertEqual(m.memberTitles, [])
    }

    func testABatchIsNamedByWhatItHoldsAndListsEveryTitleInOrder() {
        let m = model(batch(5, label: .dependencyBumps))
        XCTAssertEqual(m.headerLead, "5 dependency bumps")
        XCTAssertEqual(m.headerRest, "")
        XCTAssertEqual(m.headerLine, "5 dependency bumps")
        XCTAssertEqual(m.memberTitles, (0 ..< 5).map { "Bump package \($0)" })
    }

    func testEachBatchLabelHasItsWords() {
        XCTAssertEqual(model(batch(3, label: .dependencyBumps)).headerLead, "3 dependency bumps")
        XCTAssertEqual(model(batch(3, label: .trivialChanges)).headerLead, "3 trivial changes")
        XCTAssertEqual(model(batch(3, label: .cleanPrs)).headerLead, "3 clean PRs")
    }

    func testABatchWithNoLabelOrAnUnknownOneIsJustPRs() {
        XCTAssertEqual(model(batch(5, label: nil)).headerLead, "5 PRs")
        XCTAssertEqual(model(batch(5, label: .unknown)).headerLead, "5 PRs")
    }

    // MARK: The detail line

    func testASinglesDetailIsItsSizeAndItsChecks() {
        XCTAssertEqual(model(decision(prs: [pr(lines: 418, ci: .success)])).detailLine, "418 lines · CI passed")
        XCTAssertEqual(model(decision(prs: [pr(lines: 418, ci: .failure)])).detailLine, "418 lines · CI failed")
        XCTAssertEqual(model(decision(prs: [pr(lines: 418, ci: .pending)])).detailLine, "418 lines · CI running")
        XCTAssertEqual(model(decision(prs: [pr(lines: 418, ci: .unknown)])).detailLine, "418 lines · CI status unknown")
    }

    func testWithNoSizeTheDetailIsJustTheChecks() {
        XCTAssertEqual(model(decision(prs: [pr(lines: nil, ci: .success)])).detailLine, "CI passed")
    }

    func testABatchHasNoDetailLine() {
        XCTAssertNil(model(batch(3)).detailLine)
    }

    // MARK: The head

    func testASinglesDetailEndsWithTheFirstSevenCharactersOfTheHeadShown() {
        XCTAssertEqual(model(decision(prs: [pr(head: sampleHead)])).detailLine, "418 lines · CI passed · head 1a2b3c4")
        XCTAssertEqual(model(decision(prs: [pr(lines: nil, head: sampleHead)])).detailLine, "CI passed · head 1a2b3c4")
    }

    func testWithNoHeadTheDetailSaysNothingAboutOne() {
        XCTAssertEqual(model(decision(prs: [pr(head: "")])).detailLine, "418 lines · CI passed")
    }

    func testEveryMemberOfABatchNamesItsOwnHead() {
        let members = [
            pr("sample-org/sample-app", 7000, title: "Bump package 0", head: sampleHead),
            pr("sample-org/sample-app", 7001, title: "Bump package 1", head: "9f8e7d6c5b4a39281706f5e4d3c2b1a098765432"),
            pr("sample-org/sample-app", 7002, title: "Bump package 2", head: ""),
        ]
        let m = model(decision("batch", kind: .batch, prs: members, batchLabel: .dependencyBumps))
        XCTAssertEqual(m.memberTitles,
                       ["Bump package 0 · head 1a2b3c4", "Bump package 1 · head 9f8e7d6", "Bump package 2"])
    }

    // MARK: Who answered

    func testTheAutoTagIsShownExactlyWhenAutoModeAnswered() {
        XCTAssertTrue(model(decision(state: .posted, answered: answered(autoActor, .approve))).showsAutoTag)
        for actor in [macActor, phone, githubActor] {
            XCTAssertFalse(model(decision(state: .posted, answered: answered(actor, .approve))).showsAutoTag, "\(actor.kind)")
        }
        XCTAssertFalse(model(decision()).showsAutoTag, "nobody has answered yet")
    }

    // MARK: Perri's recommendation

    func testTheRecommendationIsInWordsWithTheFindingCounts() {
        let counts = PerriDecisionCountsWire(blocking: 2, minor: 1, nit: 0)
        XCTAssertEqual(model(decision(recommendation: .requestChanges, counts: counts)).recommendationLine,
                       "Perri recommends: Request changes · 2 blocking, 1 minor")
    }

    func testEachRecommendationHasItsWords() {
        let none = PerriDecisionCountsWire()
        let cases: [(PerriRecommendation, String)] = [
            (.approve, "Approve"), (.requestChanges, "Request changes"), (.comment, "Approve with a comment"),
            (.discuss, "Discuss"), (.skip, "Skip"),
        ]
        for (recommendation, words) in cases {
            XCTAssertEqual(model(decision(recommendation: recommendation, counts: none)).recommendationLine,
                           "Perri recommends: \(words) · no findings", "\(recommendation)")
        }
    }

    func testCountsOmitZerosAndPluraliseNits() {
        let cases: [(PerriDecisionCountsWire, String)] = [
            (PerriDecisionCountsWire(blocking: 2, minor: 1, nit: 3), "2 blocking, 1 minor, 3 nits"),
            (PerriDecisionCountsWire(blocking: 0, minor: 0, nit: 1), "1 nit"),
            (PerriDecisionCountsWire(blocking: 1, minor: 0, nit: 0), "1 blocking"),
            (PerriDecisionCountsWire(blocking: 0, minor: 2, nit: 0), "2 minor"),
            (PerriDecisionCountsWire(blocking: 1, minor: 0, nit: 2), "1 blocking, 2 nits"),
            (PerriDecisionCountsWire(), "no findings"),
        ]
        for (counts, words) in cases {
            XCTAssertEqual(model(decision(recommendation: .approve, counts: counts)).recommendationLine,
                           "Perri recommends: Approve · \(words)")
        }
    }

    func testARecommendationThisBuildDoesNotKnowHasNoLine() {
        XCTAssertNil(model(decision(recommendation: .unknown)).recommendationLine)
    }

    // MARK: Confidence, and what Perri could not check

    func testConfidenceIsShownOnlyWhenItIsNotHigh() {
        XCTAssertNil(model(decision(confidence: .high)).confidenceLine)
        XCTAssertEqual(model(decision(confidence: .medium)).confidenceLine, "Perri's confidence: medium")
        XCTAssertEqual(model(decision(confidence: .low)).confidenceLine, "Perri's confidence: low")
    }

    func testAConfidenceThisBuildDoesNotKnowReadsAsLow() {
        XCTAssertEqual(model(decision(confidence: .unknown)).confidenceLine, "Perri's confidence: low")
    }

    func testTheIncompleteLineIsShownWhenChecksWereIncompleteOrCommandsWereDenied() {
        let words = "Perri could not check everything on this PR"
        XCTAssertEqual(model(decision(checksIncomplete: true)).incompleteLine, words)
        XCTAssertEqual(model(decision(deniedCommands: 2)).incompleteLine, words)
        XCTAssertEqual(model(decision(checksIncomplete: true, deniedCommands: 1)).incompleteLine, words)
        XCTAssertNil(model(decision(checksIncomplete: false, deniedCommands: 0)).incompleteLine)
    }

    // MARK: Why auto mode did not post

    func testEveryReasonAutoModeDidNotPostIsInWords() {
        let cases: [(PerriAutoSkip, String)] = [
            (.ownPr, "authored by you: not auto-reviewed"),
            (.repoNotAllowed, "this repository is not in auto mode's list"),
            (.recommendation, "Perri did not recommend a verdict"),
            (.lowConfidence, "Perri was not confident enough"),
            (.checksIncomplete, "Perri could not check everything"),
            (.commandsDenied, "Perri could not check everything"),
            (.secretInDraft, "the review may contain a secret: read it first"),
            (.batchMember, "one PR in the batch needs you"),
            (.ciNotGreen, "checks are not green"),
            (.turnedOff, "auto mode was turned off"),
            (.rateLimit, "auto mode hit its hourly limit"),
            (.workHost, "auto mode is not allowed on this Mac"),
            (.identityChanged, "the GitHub account changed"),
            (.alreadyReviewed, "you already reviewed this head"),
            (.unsafeText, "her text has a link, mention or HTML"),
            (.authorNotTrusted, "the author is not a member or collaborator"),
            (.unknown, "auto mode did not post this"),
        ]
        for (skip, words) in cases {
            XCTAssertEqual(model(decision(autoSkip: skip, state: .open)).autoSkipLine,
                           "Not posted by auto mode: \(words)", "\(skip)")
        }
    }

    func testAutoModesReasonIsShownOnlyOnAnOpenDecision() {
        XCTAssertNil(model(decision(autoSkip: nil, state: .open)).autoSkipLine)
        let states: [PerriDecisionState] = [.left, .posting, .posted, .notPosted, .stale, .answeredOnGithub, .unknown]
        for state in states {
            XCTAssertNil(model(decision(autoSkip: .lowConfidence, state: state)).autoSkipLine, "\(state)")
        }
    }

    // MARK: Perri's reasoning

    func testReasoningIsQuotedWithCurlyQuotes() {
        XCTAssertEqual(model(decision(reasoning: "The retry loop never backs off.")).reasoningLine,
                       "\u{201C}The retry loop never backs off.\u{201D}")
    }

    func testRedactedReasoningSaysSo() {
        XCTAssertEqual(model(decision(reasoning: "A credential-shaped string was [redacted].", reasoningRedacted: true)).reasoningLine,
                       "\u{201C}A credential-shaped string was [redacted].\u{201D} (redacted)")
    }

    func testNoReasoningHasNoLine() {
        XCTAssertNil(model(decision(reasoning: "")).reasoningLine)
        XCTAssertNil(model(decision(reasoning: "", reasoningRedacted: true)).reasoningLine)
    }

    // MARK: The draft

    func testTheDraftIsItsBodyThenEachInlineCommentUnderItsPathLineAndSide() {
        let draft = PerriDraftWire(event: .requestChanges, body: "Please handle the timeout.\n\nDetails inline.", comments: [
            PerriDraftCommentWire(path: "app/Importer.php", line: 42, side: "right", body: "This loop never backs off."),
            PerriDraftCommentWire(path: "app/Legacy/Guard.php", line: 7, side: "left", body: "The guard removed here was load-bearing."),
        ])
        XCTAssertEqual(model(decision(draft: draft)).draftText, """
            Please handle the timeout.

            Details inline.

            app/Importer.php:42 (right)
            This loop never backs off.

            app/Legacy/Guard.php:7 (left)
            The guard removed here was load-bearing.
            """)
    }

    func testADraftWithNoCommentsIsJustItsBody() {
        XCTAssertEqual(model(decision(draft: PerriDraftWire(event: .approve, body: "Looks good."))).draftText, "Looks good.")
    }

    func testACommentOfSeveralLinesKeepsEveryLine() {
        let draft = PerriDraftWire(event: .approve, body: "Notes.", comments: [
            PerriDraftCommentWire(path: "a.php", line: 3, side: "right", body: "First line.\nSecond line."),
        ])
        XCTAssertEqual(model(decision(draft: draft)).draftText, "Notes.\n\na.php:3 (right)\nFirst line.\nSecond line.")
    }

    func testADraftIsNeverMarkdownOrLinksItIsShownCharacterForCharacter() {
        let body = "See [link](https://example.com/x) and <b>bold</b> and **stars** and `code`."
        let draft = PerriDraftWire(event: .approve, body: body, comments: [
            PerriDraftCommentWire(path: "a.php", line: 1, side: "right", body: "[inline](y) <i>x</i>"),
        ])
        let text = model(decision(draft: draft)).draftText
        XCTAssertEqual(text, body + "\n\na.php:1 (right)\n[inline](y) <i>x</i>")
    }

    func testHiddenCommentsMentionsAndImagesInADraftAreShownAsTyped() {
        let body = "Looks fine.\n<!-- secret -->\n@sample-reviewer please look.\n![x](https://example.com/y.png)"
        let draft = PerriDraftWire(event: .approve, body: body, comments: [
            PerriDraftCommentWire(path: "a.php", line: 1, side: "right", body: "<!-- inline secret --> @sample-author"),
        ])
        XCTAssertEqual(model(decision(draft: draft)).draftText,
                       body + "\n\na.php:1 (right)\n<!-- inline secret --> @sample-author")
    }

    func testAnEmptyDraftSaysItIsEmpty() {
        XCTAssertEqual(model(decision(draft: PerriDraftWire(event: .approve, body: "", comments: []))).draftText, "(empty)")
    }

    func testNoDraftIsNoText() {
        XCTAssertNil(model(decision(draft: nil)).draftText)
    }

    // MARK: The buttons

    private func labels(_ d: PerriDecisionWire) -> [String] { model(d).buttons.map(\.label) }
    private func answers(_ d: PerriDecisionWire) -> [PerriAnswer] { model(d).buttons.map(\.answer) }

    func testWhenPerriRecommendsChangesRequestChangesComesFirst() {
        let d = decision(recommendation: .requestChanges, answers: [.approve, .requestChanges, .leave])
        let buttons = model(d).buttons
        XCTAssertEqual(buttons.map(\.answer), [.requestChanges, .approve])
        XCTAssertEqual(buttons.map(\.label), ["Request changes", "Approve without her comments"])
    }

    func testTheRecommendedAnswerComesFirstWhicheverOrderTheDaemonOffersThem() {
        XCTAssertEqual(answers(decision(recommendation: .requestChanges, answers: [.approve, .requestChanges])),
                       [.requestChanges, .approve])
        XCTAssertEqual(answers(decision(recommendation: .requestChanges, answers: [.requestChanges, .approve])),
                       [.requestChanges, .approve])
        XCTAssertEqual(answers(decision(recommendation: .approve, answers: [.requestChanges, .approve])),
                       [.approve, .requestChanges])
        XCTAssertEqual(answers(decision(recommendation: .comment, answers: [.requestChanges, .approve, .leave])),
                       [.approve, .requestChanges], "approve with a comment recommends approve")
    }

    func testApproveIsJustApproveWhenPerriRecommendsApproving() {
        let d = decision(recommendation: .approve, answers: [.approve, .requestChanges])
        XCTAssertEqual(labels(d), ["Approve", "Request changes"])
    }

    func testOnlyTheAnswersTheDaemonOffersAreButtonsAndLeaveIsNeverOne() {
        let approveOnly = decision(recommendation: .approve, answers: [.approve, .leave])
        XCTAssertEqual(labels(approveOnly), ["Approve"])

        let changesOnly = decision(recommendation: .requestChanges, answers: [.requestChanges, .leave])
        XCTAssertEqual(labels(changesOnly), ["Request changes"])
    }

    func testTheApproveButtonAgainstChangesKeepsItsWordsEvenWhenItIsTheOnlyOne() {
        let d = decision(recommendation: .requestChanges, answers: [.approve, .leave])
        XCTAssertEqual(labels(d), ["Approve without her comments"])
    }

    func testAnAnswerThisBuildDoesNotKnowIsNeverAButton() {
        let d = decision(recommendation: .approve, answers: [.approve, .unknown, .leave])
        XCTAssertEqual(answers(d), [.approve])
    }

    func testWithoutARecommendationThisBuildKnowsTheButtonsFollowTheDaemonsOrder() {
        let d = decision(recommendation: .unknown, answers: [.approve, .requestChanges, .leave])
        XCTAssertEqual(answers(d), [.approve, .requestChanges])
        XCTAssertEqual(labels(d), ["Approve", "Request changes"])
    }

    func testABatchOffersApprove() {
        XCTAssertEqual(labels(batch(3, answers: [.approve, .leave])), ["Approve"])
    }

    func testAMatterToTalkThroughOrASkippedPRHasNoButtons() {
        XCTAssertTrue(model(decision(recommendation: .discuss, answers: [.approve, .requestChanges, .leave])).buttons.isEmpty)
        XCTAssertTrue(model(decision(recommendation: .skip, answers: [.approve, .requestChanges, .leave])).buttons.isEmpty)
    }

    func testADecisionThatIsNoLongerOpenOrLeftHasNoButtonsWhateverItsAnswersSay() {
        let states: [PerriDecisionState] = [.posting, .posted, .notPosted, .stale, .answeredOnGithub, .unknown]
        for state in states {
            let d = decision(recommendation: .approve, state: state, answers: [.approve, .requestChanges, .leave])
            XCTAssertTrue(model(d).buttons.isEmpty, "\(state)")
        }
    }

    func testADecisionWithNoAnswersOrOnlyLeaveHasNoButtons() {
        XCTAssertTrue(model(decision(recommendation: .approve, answers: [])).buttons.isEmpty)
        XCTAssertTrue(model(decision(recommendation: .approve, state: .left, answers: [.leave])).buttons.isEmpty)
        XCTAssertTrue(model(decision(recommendation: .approve, state: .open, answers: [.leave])).buttons.isEmpty)
    }

    func testADecisionLeftForLaterKeepsItsButtonsWhenItHasAnswers() {
        let d = decision(recommendation: .requestChanges, state: .left, answers: [.requestChanges, .approve])
        XCTAssertEqual(labels(d), ["Request changes", "Approve without her comments"])
    }

    // MARK: The confirmation

    func testApprovingAgainstPerrisRecommendationAsksAboutThatAndNamesThePR() {
        let d = decision(recommendation: .requestChanges, answers: [.requestChanges, .approve])
        XCTAssertEqual(model(d).confirmation(for: .approve),
                       "Approve sample-org/sample-app #6463 against Perri's recommendation?")
    }

    func testASinglesConfirmationSaysWhatWillBePostedAndWhere() {
        let d = decision(prs: [pr("sample-org/sample-app", 6463)], recommendation: .requestChanges,
                         answers: [.requestChanges, .approve])
        XCTAssertEqual(model(d).confirmation(for: .requestChanges), "Request changes on sample-org/sample-app #6463?")
        let approving = decision(prs: [pr("sample-org/sample-app", 6463)], recommendation: .approve)
        XCTAssertEqual(model(approving).confirmation(for: .approve), "Approve sample-org/sample-app #6463?")
    }

    func testABatchConfirmsApprovingThemAsYou() {
        XCTAssertEqual(model(batch(3)).confirmation(for: .approve), "Approve these 3 PRs on GitHub as you?")
    }

    // MARK: The status line

    func testAnOpenDecisionWithNothingToSayHasNoStatus() {
        XCTAssertNil(status(decision(recommendation: .approve, state: .open)))
        XCTAssertNil(status(decision(recommendation: .requestChanges, state: .left, answers: [.requestChanges, .approve])))
    }

    func testAStateThisBuildDoesNotKnowSaysSo() {
        XCTAssertEqual(status(decision(state: .unknown)), "Unknown state on kobe")
    }

    func testPostingSaysSoAndSaysWhenAutoModeIsPosting() {
        XCTAssertEqual(status(decision(state: .posting, answered: answered(macActor, .approve))), "Posting\u{2026}")
        XCTAssertEqual(status(decision(state: .posting, answered: answered(phone, .approve))), "Posting\u{2026}")
        XCTAssertEqual(status(decision(state: .posting, answered: answered(autoActor, .approve))), "Posting by auto mode\u{2026}")
    }

    func testAPostedReviewSaysWhatWasPostedWhereFromAndWhen() {
        XCTAssertEqual(status(decision(state: .posted, answered: answered(macActor, .approve))),
                       "Approved on this Mac · 7:42 am")
        XCTAssertEqual(status(decision(state: .posted, answered: answered(phone, .requestChanges))),
                       "Changes requested from Sample iPhone · 7:42 am")
        XCTAssertEqual(status(decision(state: .posted, answered: answered(autoActor, .approve))),
                       "Approved by auto mode · 7:42 am")
        XCTAssertEqual(status(decision(state: .posted, answered: answered(macActor, .requestChanges, at: instant(19, 5)))),
                       "Changes requested on this Mac · 7:05 pm")
    }

    func testAnAutoModePostIsNeverSaidToBeOnThisMac() {
        let text = status(decision(state: .posted, answered: answered(autoActor, .approve))) ?? ""
        XCTAssertFalse(text.contains("on this Mac"), text)
        let posting = status(decision(state: .posting, answered: answered(autoActor, .approve))) ?? ""
        XCTAssertFalse(posting.contains("on this Mac"), posting)
    }

    func testAnAnswerThatWasMadeOnGitHubSaysSo() {
        XCTAssertEqual(status(decision(state: .answeredOnGithub, answered: answered(githubActor, .approve))),
                       "Answered on GitHub · 7:42 am")
    }

    func testEachReasonAReviewWasNotPostedIsInWords() {
        let cases: [(PerriNotPostedReason?, String)] = [
            (.headMoved, "Changed on GitHub since Perri read it"),
            (.prClosed, "The PR is closed"),
            (.ownPr, "This is your own PR"),
            (.anchorGone, "A commented line is no longer in the diff"),
            (.githubUnreachable, "GitHub was not reachable: try again"),
            (.githubRefused, "GitHub refused it"),
            (.rateLimited, "GitHub is rate-limiting: try again later"),
            (.outcomeUnknown, "Check it on GitHub: it may have been posted"),
            (.turnedOff, "Auto mode was turned off"),
            (.ciNotGreen, "Checks are not green"),
            (.identityChanged, "The GitHub account changed"),
            (.unknown, "Not posted"),
            (nil, "Not posted"),
        ]
        for (reason, words) in cases {
            let d = decision(state: .notPosted, answered: answered(macActor, .approve), outcome: PerriOutcomeWire(reason: reason))
            XCTAssertEqual(status(d), words, "\(String(describing: reason))")
        }
        XCTAssertEqual(status(decision(state: .notPosted, answered: answered(macActor, .approve), outcome: nil)), "Not posted")
    }

    func testABatchThatPartlyPostedSaysHowManyWentOutBeforeWhyTheRestDidNot() {
        let d = batchPartiallyPosted()
        XCTAssertEqual(status(d), "Posted to 1 of 2 PRs · Changed on GitHub since Perri read it")
    }

    private func batchPartiallyPosted() -> PerriDecisionWire {
        decision("partial", kind: .batch, prs: [pr("sample-org/sample-app", 7004), pr("sample-org/sample-app", 7005)],
                 batchLabel: .trivialChanges, state: .notPosted, answered: answered(macActor, .approve),
                 outcome: PerriOutcomeWire(reason: .headMoved, reviewIds: [303]))
    }

    func testAStaleDecisionSaysItChanged() {
        XCTAssertEqual(status(decision(recommendation: .comment, state: .stale, answers: [])), "Changed since Perri read it")
    }

    func testAMatterToTalkThroughOrASkippedPRSaysSo() {
        XCTAssertEqual(status(decision(recommendation: .discuss, state: .open, answers: [])), "Perri wants to talk this through")
        XCTAssertEqual(status(decision(recommendation: .discuss, state: .left, answers: [])), "Perri wants to talk this through")
        XCTAssertEqual(status(decision(recommendation: .skip, state: .open, answers: [])), "Perri skipped this PR")
    }

    func testADecisionLeftFromADeviceSaysWhoLeftItForTheHostAndWhen() {
        let d = decision(recommendation: .requestChanges, state: .left, answered: answered(phone, .leave, at: instant(7, 40)),
                         answers: [.requestChanges, .approve])
        XCTAssertEqual(status(d), "Left for kobe from Sample iPhone · 7:40 am")
        XCTAssertEqual(labels(d), ["Request changes", "Approve without her comments"], "and it can still be answered here")
    }

    // MARK: Losing a race

    func testAnAnswerThatLostTheRaceSaysWhoWonAndWhatTheyAnswered() {
        let openD = decision(recommendation: .approve, answers: [.approve, .requestChanges])
        let cases: [(PerriActorWire, PerriAnswer, String)] = [
            (phone, .approve, "Already approved from Sample iPhone"),
            (macActor, .approve, "Already approved on this Mac"),
            (autoActor, .approve, "Already approved by auto mode"),
            (githubActor, .approve, "Already approved on GitHub"),
            (phone, .requestChanges, "Already requested changes from Sample iPhone"),
            (macActor, .requestChanges, "Already requested changes on this Mac"),
            (phone, .leave, "Already left for kobe from Sample iPhone"),
            (phone, .unknown, "Already answered from Sample iPhone"),
        ]
        for (by, answer, words) in cases {
            XCTAssertEqual(status(openD, last: .answeredElsewhere(by: by, answer: answer)), words, "\(by.kind) \(answer)")
        }
    }

    func testAFailedSaveOrANonOperatorAppSaysCouldNotPost() {
        let openD = decision(recommendation: .approve)
        XCTAssertEqual(status(openD, last: .saveFailed), "Could not post: try again")
        XCTAssertEqual(status(openD, last: .notOperatorApp), "Could not post: try again")
    }

    func testEveryRefusalAndAFailedSendHasItsOwnLineOnAnOpenOrLeftDecision() {
        let cases: [(PerriAnswerResult, String)] = [
            (.notSent, "Not sent: try again"),
            (.changedSinceShown, "This review changed. Look at it again before posting."),
            (.notOffered, "Not posted: that answer is no longer offered"),
            (.stale, "Not posted: changed since Perri read it"),
            (.notOpen, "Not posted: this decision is no longer open"),
            (.unknown, "Unknown reply: check it on GitHub"),
        ]
        for state: PerriDecisionState in [.open, .left] {
            let d = decision(recommendation: .approve, state: state)
            for (last, words) in cases {
                XCTAssertEqual(status(d, last: last), words, "\(state) \(last)")
            }
        }
    }

    func testAnAcceptedAnswerSaysNothingUntilTheListDoes() {
        XCTAssertNil(status(decision(recommendation: .approve), last: .accepted))
    }

    func testAFailedSendKeepsTheButtonsSoItCanBeTriedAgain() {
        let d = decision(recommendation: .requestChanges, answers: [.requestChanges, .approve, .leave])
        XCTAssertEqual(model(d, last: .notSent).buttons.map(\.answer), [.requestChanges, .approve])
    }

    /// Left from a device and then answered here: what happened to this Mac's answer is what must show.
    func testAFailedSendShowsOnADecisionThatWasLeftFromADevice() {
        let d = decision(recommendation: .requestChanges, state: .left, answered: answered(phone, .leave, at: instant(7, 40)),
                         answers: [.requestChanges, .approve])
        XCTAssertEqual(status(d, last: .notSent), "Not sent: try again")
    }

    // MARK: Sending

    func testWhileAnAnswerIsBeingSentThereAreNoButtonsAndItSaysSending() {
        for state: PerriDecisionState in [.open, .left] {
            let d = decision(recommendation: .requestChanges, state: state, answers: [.requestChanges, .approve])
            let m = model(d, sending: true)
            XCTAssertTrue(m.buttons.isEmpty, "\(state)")
            XCTAssertEqual(m.statusLine, "Sending\u{2026}", "\(state)")
        }
    }

    func testSendingOutranksAnEarlierResultAndWhoLeftIt() {
        let d = decision(recommendation: .requestChanges, state: .left, answered: answered(phone, .leave, at: instant(7, 40)),
                         answers: [.requestChanges, .approve])
        XCTAssertEqual(status(d, sending: true), "Sending\u{2026}")
        XCTAssertEqual(status(decision(recommendation: .approve), last: .saveFailed, sending: true), "Sending\u{2026}")
    }

    func testOnceTheDaemonShowsItMovedOnTheCardSaysThatAndNotSending() {
        XCTAssertEqual(status(decision(state: .posting, answered: answered(macActor, .approve)), sending: true),
                       "Posting\u{2026}")
        XCTAssertEqual(status(decision(state: .posted, answered: answered(macActor, .approve)), sending: true),
                       "Approved on this Mac · 7:42 am")
        XCTAssertEqual(status(decision(state: .stale, answers: []), sending: true), "Changed since Perri read it")
    }

    func testALeftDecisionShowsTheLostRaceToo() {
        let left = decision(recommendation: .requestChanges, state: .left, answers: [.requestChanges, .approve])
        XCTAssertEqual(status(left, last: .answeredElsewhere(by: phone, answer: .approve)), "Already approved from Sample iPhone")
        XCTAssertEqual(status(left, last: .saveFailed), "Could not post: try again")
    }

    func testAResultIsIgnoredOnceTheDecisionIsNeitherOpenNorLeft() {
        let lost = PerriAnswerResult.answeredElsewhere(by: phone, answer: .approve)
        XCTAssertEqual(status(decision(state: .posting, answered: answered(macActor, .approve)), last: .saveFailed), "Posting\u{2026}")
        XCTAssertEqual(status(decision(state: .posted, answered: answered(macActor, .approve)), last: lost),
                       "Approved on this Mac · 7:42 am")
        XCTAssertEqual(status(decision(state: .stale, answers: []), last: .saveFailed), "Changed since Perri read it")
        XCTAssertEqual(status(decision(state: .unknown), last: .saveFailed), "Unknown state on kobe")
        XCTAssertEqual(status(decision(state: .answeredOnGithub, answered: answered(githubActor, .approve)), last: lost),
                       "Answered on GitHub · 7:42 am")
    }

    func testPerriWantingToTalkItThroughOutranksALostRace() {
        let discuss = decision(recommendation: .discuss, answers: [])
        XCTAssertEqual(status(discuss, last: .saveFailed), "Perri wants to talk this through")
    }

    // MARK: The golden decisions as inputs

    func testTheGoldensOpenSingleReadsAsTheCardWillShowIt() throws {
        let m = model(try XCTUnwrap(try goldenDecisions()["open-single00000000000"]))
        XCTAssertEqual(m.headerLine, "sample-app #6463 · Sample change 6463 · by sample-author")
        XCTAssertEqual(m.detailLine, "61 lines · CI passed · head aaaaaaa")
        XCTAssertEqual(m.recommendationLine, "Perri recommends: Request changes · 2 blocking, 1 minor")
        XCTAssertEqual(m.confidenceLine, "Perri's confidence: medium")
        XCTAssertNil(m.incompleteLine)
        XCTAssertNil(m.autoSkipLine)
        XCTAssertEqual(m.reasoningLine, "\u{201C}The retry loop never backs off.\u{201D}")
        XCTAssertEqual(m.buttons.map(\.label), ["Request changes", "Approve without her comments"])
        XCTAssertEqual(m.buttons.map(\.answer), [.requestChanges, .approve])
        XCTAssertNil(m.statusLine)
        XCTAssertEqual(m.draftText, """
            Please handle the timeout.

            Details inline.

            app/Importer.php:42 (right)
            This loop never backs off.

            app/Legacy/Guard.php:7 (left)
            The guard removed here was load-bearing.
            """)
        XCTAssertEqual(m.confirmation(for: .approve),
                       "Approve sample-org/sample-app #6463 against Perri's recommendation?")
        XCTAssertEqual(m.confirmation(for: .requestChanges), "Request changes on sample-org/sample-app #6463?")
    }

    func testTheGoldensOpenBatchReadsAsABatch() throws {
        let m = model(try XCTUnwrap(try goldenDecisions()["batch-open000000000000"]))
        XCTAssertEqual(m.headerLine, "3 dependency bumps")
        XCTAssertEqual(m.memberTitles, [
            "Sample change 7001 · head 2222222", "Sample change 7002 · head 3333333", "Sample change 7003 · head 4444444",
        ])
        XCTAssertNil(m.detailLine)
        XCTAssertEqual(m.buttons.map(\.label), ["Approve"])
        XCTAssertEqual(m.confirmation(for: .approve), "Approve these 3 PRs on GitHub as you?")
    }

    func testTheGoldensAutoSkipDecisionSaysWhyAutoModeLeftItAndWhatPerriCouldNotCheck() throws {
        let m = model(try XCTUnwrap(try goldenDecisions()["open-auto-skip00000000"]))
        XCTAssertEqual(m.autoSkipLine, "Not posted by auto mode: Perri was not confident enough")
        XCTAssertEqual(m.confidenceLine, "Perri's confidence: low")
        XCTAssertEqual(m.incompleteLine, "Perri could not check everything on this PR")
        XCTAssertEqual(m.reasoningLine, "\u{201C}A credential-shaped string was [redacted].\u{201D} (redacted)")
        XCTAssertEqual(m.buttons.map(\.label), ["Approve"])
        XCTAssertFalse(m.showsAutoTag)
    }

    func testTheGoldensPostedAndAnsweredDecisionsSayWhoAndWhen() throws {
        // 2026-12-01T10:00:00Z is 4:00 am in UTC-6.
        let all = try goldenDecisions()
        XCTAssertEqual(model(try XCTUnwrap(all["posted-device000000000"])).statusLine, "Approved from Sample iPhone \u{00B7} 4:00 am")
        let auto = model(try XCTUnwrap(all["auto-posted00000000000"]))
        XCTAssertEqual(auto.statusLine, "Approved by auto mode \u{00B7} 4:00 am")
        XCTAssertTrue(auto.showsAutoTag)
        XCTAssertEqual(model(try XCTUnwrap(all["on-github0000000000000"])).statusLine, "Answered on GitHub \u{00B7} 4:00 am")
        XCTAssertEqual(model(try XCTUnwrap(all["posting000000000000000"])).statusLine, "Posting\u{2026}")
        for id in ["posting000000000000000", "posted-device000000000", "on-github0000000000000", "auto-posted00000000000"] {
            XCTAssertTrue(model(try XCTUnwrap(all[id])).buttons.isEmpty, id)
        }
    }

    func testTheGoldensNotPostedDecisionsSayWhy() throws {
        let all = try goldenDecisions()
        XCTAssertEqual(model(try XCTUnwrap(all["not-posted000000000000"])).statusLine, "Changed on GitHub since Perri read it")
        XCTAssertEqual(model(try XCTUnwrap(all["batch-partial000000000"])).statusLine,
                       "Posted to 1 of 2 PRs \u{00B7} Changed on GitHub since Perri read it")
    }

    func testTheGoldensLeftStaleAndDiscussDecisions() throws {
        let all = try goldenDecisions()
        let discuss = model(try XCTUnwrap(all["left-discuss0000000000"]))
        XCTAssertEqual(discuss.statusLine, "Perri wants to talk this through")
        XCTAssertTrue(discuss.buttons.isEmpty)
        XCTAssertNil(discuss.draftText)

        let left = model(try XCTUnwrap(all["left-request-changes00"]))
        XCTAssertEqual(left.buttons.map(\.label), ["Request changes", "Approve without her comments"])
        XCTAssertNil(left.statusLine)

        let stale = model(try XCTUnwrap(all["stale-comment000000000"]))
        XCTAssertEqual(stale.statusLine, "Changed since Perri read it")
        XCTAssertTrue(stale.buttons.isEmpty)
    }
}

// MARK: - The order of the list

final class PerriDecisionsOrderTests: XCTestCase {

    private func d(_ id: String, _ state: PerriDecisionState) -> PerriDecisionWire {
        decision(id, state: state)
    }

    func testOpenAndLeftComeFirstThenPostingThenTheEndedOnesEachInTheDaemonsOrder() {
        let input = [
            d("posted1", .posted), d("open1", .open), d("posting1", .posting), d("left1", .left), d("stale1", .stale),
            d("open2", .open), d("posting2", .posting), d("notposted1", .notPosted), d("github1", .answeredOnGithub),
            d("unknown1", .unknown), d("left2", .left),
        ]
        XCTAssertEqual(PerriDecisionsOrder.sorted(input).map(\.id), [
            "open1", "left1", "open2", "left2",
            "posting1", "posting2",
            "posted1", "stale1", "notposted1", "github1", "unknown1",
        ])
    }

    func testAnEmptyListStaysEmptyAndAnOrderedListIsUnchanged() {
        XCTAssertTrue(PerriDecisionsOrder.sorted([]).isEmpty)
        let ordered = [d("a", .open), d("b", .left), d("c", .posting), d("e", .posted)]
        XCTAssertEqual(PerriDecisionsOrder.sorted(ordered).map(\.id), ["a", "b", "c", "e"])
    }

    func testSortingTwiceChangesNothing() {
        let input = [d("p", .posted), d("o", .open), d("g", .posting), d("l", .left)]
        let once = PerriDecisionsOrder.sorted(input)
        XCTAssertEqual(PerriDecisionsOrder.sorted(once).map(\.id), once.map(\.id))
    }
}
