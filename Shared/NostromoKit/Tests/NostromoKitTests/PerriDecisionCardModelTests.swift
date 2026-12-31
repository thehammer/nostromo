// NostromoKit — PerriDecisionCardModelTests.swift
//
// What the phone's decision card says, offers and allows (`PerriDecisionCardModel`), and which cards are
// listed (`PerriDecisionList`). Pure: a fixed `now` and a fixed time zone, no wall clock. The words are
// the product, and an enabled button posts to GitHub as the operator, so what these guard:
//   * every line, exactly;
//   * which answers are offered, marked and enabled; each condition alone disables, Leave included;
//   * a protected, discuss or withheld card offers no more than it may, whatever the Mac sent;
//   * an answer that posts Perri's text is possible only once that text was read;
//   * only this phone's own answer reads as this phone's;
//   * only a finished decision, with nothing this phone still has to say about it, folds into "Done".

import XCTest
@testable import NostromoKit

final class PerriDecisionCardModelTests: XCTestCase {

    private typealias Fx = PerriDecisionFixtures
    private typealias Model = PerriDecisionCardModel
    private typealias Phase = PerriAnswerAttempt.Phase
    private typealias Edit = (inout [String: Any]) -> Void

    // MARK: - Times (America/Chicago)

    private let chicago = TimeZone(identifier: "America/Chicago")!
    private let tokyo = TimeZone(identifier: "Asia/Tokyo")!

    /// 2026-12-29, 3:00 pm in Chicago.
    private let nowMs: Int64 = 1_798_578_000_000
    /// The same day, 7:42 am.
    private let at742: Int64 = 1_798_551_720_000
    /// The day before, 7:42 am.
    private let yesterday742: Int64 = 1_798_465_320_000
    private let hour: Int64 = 3_600_000

    private func date(_ ms: Int64) -> Date { Date(timeIntervalSince1970: TimeInterval(ms) / 1000) }

    // MARK: - Builders

    private let nonce = "n0Nc3-n0Nc3_n0Nc3-n0Nc"

    private func input(_ card: PerriDeviceDecisionCard, device: String = "iPhone",
                       reading: PerriReviewReading? = nil, attempt: PerriAnswerAttempt? = nil,
                       timeZone: TimeZone? = nil) -> PerriDecisionCardInput {
        PerriDecisionCardInput(host: "studio", card: card, device: device, reading: reading, attempt: attempt,
                               now: date(nowMs), timeZone: timeZone ?? chicago)
    }

    private func model(_ golden: String = "single", device: String = "iPhone", reading: PerriReviewReading? = nil,
                       attempt: PerriAnswerAttempt? = nil, timeZone: TimeZone? = nil,
                       _ edit: Edit = { _ in }) throws -> Model {
        Model(input(try Fx.card(golden, edit), device: device, reading: reading, attempt: attempt,
                    timeZone: timeZone))
    }

    private func attempt(_ phase: Phase, _ answer: PerriDecideAnswer = .requestChanges,
                         nonce: String? = nil) -> PerriAnswerAttempt {
        PerriAnswerAttempt(id: "tap-1", answer: answer, nonce: nonce ?? self.nonce, phase: phase)
    }

    private func reading(_ event: PerriDeviceReviewEvent = .requestChanges,
                         isRead: Bool = true) -> PerriReviewReading {
        PerriReviewReading(event: event, digest: "digest-of-what-was-read", isRead: isRead)
    }

    /// An open single card recommending approval whose approval posts her text.
    private let approveWithText: Edit = { object in
        object["recommendation"] = "approve"
        object["answers"] = ["approve", "leave"]
        Fx.setReview(&object, ["event": "approve", "has_text": true, "comment_count": 0])
    }

    private func answered(_ kind: String, _ name: String, _ answer: String, at: Int64) -> [String: Any] {
        ["by": ["kind": kind, "name": name], "answer": answer, "at_ms": at]
    }

    private func ended(_ state: String, _ by: [String: Any]?) -> Edit {
        { object in
            object["state"] = state
            object["answers"] = [String]()
            if let by { object["answered"] = by }
        }
    }

    private func labels(_ model: Model) -> [String] { model.buttons.map(\.label) }
    private func offered(_ model: Model) -> [PerriDecideAnswer] { model.buttons.map(\.answer) }
    private func recommended(_ model: Model) -> [PerriDecideAnswer] {
        model.buttons.filter(\.isRecommended).map(\.answer)
    }

    // MARK: - The header, the details and the findings

    func testASingleCardNamesThePRItsTitleAuthorSizeAndChecks() throws {
        let m = try model()

        XCTAssertEqual(m.headerLead, "web-app #6463")
        XCTAssertEqual(m.headerRest, " · Retry the export upload · by dana-k")
        XCTAssertEqual(m.detailLine, "418 lines · CI passed")
        XCTAssertEqual(m.memberLines, [])
        XCTAssertEqual(m.host, "studio")
    }

    func testTheDetailLineSaysTheSizeWhenKnownAndTheChecksInWords() throws {
        let cases: [(lines: Any, ci: String, text: String)] = [
            (1, "success", "1 line · CI passed"),
            (2, "pending", "2 lines · CI pending"),
            (418, "failure", "418 lines · CI failed"),
            (418, "unknown", "418 lines · CI unknown"),
            (NSNull(), "success", "CI passed"),
        ]
        for c in cases {
            let m = try model { Fx.setPR(&$0, ["changed_lines": c.lines, "ci": c.ci]) }

            XCTAssertEqual(m.detailLine, c.text)
        }
    }

    func testABatchCardCountsItsPRsByLabelAndListsThem() throws {
        let m = try model("batch-3")

        XCTAssertEqual(m.headerLead, "3 dependency bumps")
        XCTAssertEqual(m.headerRest, "")
        XCTAssertEqual(m.memberLines, [
            "web-app #101 · Bump serde from 1.0.210 to 1.0.215",
            "web-app #102 · Bump tokio from 1.40.0 to 1.41.1",
            "api #77 · Bump rustls from 0.23.13 to 0.23.16",
        ])

        let words: [(Any, String)] = [
            ("trivial_changes", "3 trivial changes"), ("clean_prs", "3 clean PRs"),
            ("misc_prs", "3 PRs"), (NSNull(), "3 PRs"),
        ]
        for (label, text) in words {
            XCTAssertEqual(try model("batch-3") { $0["batch_label"] = label }.headerLead, text)
        }
    }

    func testABatchShowsTheWorstChecksOfItsMembers() throws {
        let cases: [([String], String)] = [
            (["success", "success", "success"], "CI passed"),
            (["success", "unknown", "success"], "CI unknown"),
            (["unknown", "pending", "success"], "CI pending"),
            (["pending", "success", "failure"], "CI failed"),
        ]
        for (states, text) in cases {
            let m = try model("batch-3") { object in
                for (index, ci) in states.enumerated() { Fx.setPR(&object, index, ["ci": ci]) }
            }

            XCTAssertEqual(m.detailLine, text, "\(states)")
        }
    }

    func testTheCountsLineSaysWhatPerriFound() throws {
        let cases: [(blocking: Int, minor: Int, nit: Int, text: String)] = [
            (2, 1, 0, "2 blocking, 1 minor"),
            (0, 0, 1, "1 nit"),
            (0, 0, 2, "2 nits"),
            (0, 0, 0, "no findings"),
        ]
        for c in cases {
            let m = try model { $0["counts"] = ["blocking": c.blocking, "minor": c.minor, "nit": c.nit] }

            XCTAssertEqual(m.countsLine, c.text)
        }
    }

    // MARK: - Her recommendation and reasoning

    func testTheRecommendationLineSaysWhatPerriRecommends() throws {
        let cases: [(golden: String, word: String, line: String?)] = [
            ("single", "request_changes", "Perri recommends: Request changes"),
            ("single", "approve", "Perri recommends: Approve"),
            ("single", "comment", "Perri recommends: Approve with a comment"),
            ("single", "discuss", "Perri recommends: Discuss"),
            ("single", "shrug", nil),
            ("batch-3", "approve", "Perri recommends: Approve all"),
        ]
        for c in cases {
            XCTAssertEqual(try model(c.golden) { $0["recommendation"] = c.word }.recommendationLine, c.line, c.word)
        }
    }

    func testTheReasoningIsQuotedWithheldToTheMacOrAbsent() throws {
        XCTAssertEqual(try model().reasoningLine,
                       "\u{201C}The retry loop has no backoff, so an outage spins the worker.\u{201D}")
        XCTAssertEqual(try model { $0["reasoning"] = ""; $0["reasoning_withheld"] = true }.reasoningLine,
                       "Details on studio")
        XCTAssertNil(try model { $0["reasoning"] = "" }.reasoningLine)
    }

    func testReadTheReviewIsOfferedWithItsCommentCount() throws {
        let cases: [(Int, String)] = [
            (2, "Read the review (2 comments)"), (1, "Read the review (1 comment)"), (0, "Read the review"),
        ]
        for (count, title) in cases {
            XCTAssertEqual(try model { Fx.setReview(&$0, ["comment_count": count]) }.readReviewTitle, title)
        }
    }

    func testReadTheReviewIsNotOfferedWhenThereIsNothingThisPhoneMayRead() throws {
        XCTAssertNil(try model { Fx.setReview(&$0, ["has_text": false]) }.readReviewTitle)
        XCTAssertNil(try model("single", ended("posted", nil)).readReviewTitle)
        for word in ["protected", "secret", "too_long", "classified"] {
            XCTAssertNil(try model { Fx.setReview(&$0, ["text_withheld": word]) }.readReviewTitle, word)
        }
    }

    func testWithheldTextSaysWhereToReadIt() throws {
        let cases: [(String, String)] = [
            ("secret", "Contains something that looks like a secret: read it on studio"),
            ("too_long", "Too long to read here: read it on studio"),
            ("classified", "Read it on studio"),
            ("protected", "Details on studio"),
        ]
        for (word, line) in cases {
            XCTAssertEqual(try model { Fx.setReview(&$0, ["text_withheld": word]) }.withheldLine, line, word)
        }
        XCTAssertNil(try model().withheldLine)
        XCTAssertNil(try model("protected").withheldLine, "the reasoning line already says Details on studio")
        XCTAssertEqual(try model("protected").reasoningLine, "Details on studio")
    }

    func testADiscussDecisionSaysToAnswerItOnTheMacAndOffersOnlyLeave() throws {
        let m = try model { $0["recommendation"] = "discuss" }

        XCTAssertEqual(m.discussLine, "Perri wants to talk this through · " + ReasonPhrases.answerOn(host: "studio"))
        XCTAssertEqual(offered(m), [.leave], "even though the Mac sent three answers")
        XCTAssertEqual(recommended(m), [])
        XCTAssertFalse(m.canPostHere)
        XCTAssertNil(try model().discussLine)
    }

    func testEveryReasonAutoModeDidNotPostIsInWords() throws {
        let cases: [(String, String)] = [
            ("own_pr", "authored by you: not auto-reviewed"),
            ("repo_not_allowed", "this repository is not in auto mode's list"),
            ("recommendation", "Perri did not recommend a verdict"),
            ("low_confidence", "Perri was not confident enough"),
            ("checks_incomplete", "Perri could not check everything"),
            ("commands_denied", "Perri could not check everything"),
            ("secret_in_draft", "the review may contain a secret: read it first"),
            ("batch_member", "one PR in the batch needs you"),
            ("ci_not_green", "checks are not green"),
            ("turned_off", "auto mode was turned off"),
            ("rate_limit", "auto mode hit its hourly limit"),
            ("work_host", "auto mode is not allowed on this Mac"),
            ("identity_changed", "the GitHub account changed"),
            ("already_reviewed", "you already reviewed this head"),
            ("unsafe_text", "her text has a link, mention or HTML"),
            ("author_not_trusted", "the author is not a member or collaborator"),
            ("mood", "auto mode did not post this"),
        ]
        for (word, words) in cases {
            XCTAssertEqual(try model { $0["auto_skip"] = word }.autoSkipLine,
                           "Not posted by auto mode: \(words)", word)
        }
        XCTAssertNil(try model().autoSkipLine)
        XCTAssertNil(try model { $0["auto_skip"] = "own_pr"; $0["state"] = "stale" }.autoSkipLine)
    }

    func testOnlyAnAnswerByAutoModeIsTagged() throws {
        XCTAssertTrue(try model("single", ended("posted", answered("auto", "studio", "approve", at: at742))).showsAutoTag)
        for kind in ["mac", "device", "github"] {
            XCTAssertFalse(try model("single", ended("posted", answered(kind, "studio", "approve", at: at742))).showsAutoTag,
                           kind)
        }
        XCTAssertFalse(try model().showsAutoTag)
    }

    // MARK: - The buttons

    func testTheButtonsKeepTheMacsOrderAndMarkTheRecommendation() throws {
        let m = try model()

        XCTAssertEqual(offered(m), [.requestChanges, .approve, .leave])
        XCTAssertEqual(labels(m), ["Request changes", "Approve without her comments", "Leave for studio"])
        XCTAssertEqual(recommended(m), [.requestChanges])

        let reordered = try model { $0["answers"] = ["leave", "request_changes"] }
        XCTAssertEqual(offered(reordered), [.leave, .requestChanges])
    }

    func testApproveAndCommentRecommendationsMarkApprove() throws {
        for word in ["approve", "comment"] {
            let m = try model { approveWithText(&$0); $0["recommendation"] = word }

            XCTAssertEqual(labels(m), ["Approve", "Leave for studio"], word)
            XCTAssertEqual(recommended(m), [.approve], word)
        }
    }

    func testABatchOffersApproveAll() throws {
        let m = try model("batch-3")

        XCTAssertEqual(labels(m), ["Approve all", "Leave for studio"])
        XCTAssertEqual(recommended(m), [.approve])
    }

    func testAnApprovalIsNeverMarkedOnARequestChangesDecision() throws {
        let m = try model { $0["answers"] = ["approve", "leave"] }

        XCTAssertEqual(labels(m), ["Approve without her comments", "Leave for studio"])
        XCTAssertEqual(recommended(m), [])
    }

    func testApprovingOverHerRequestForChangesWaitsForHerReviewToBeRead() throws {
        let unread = try model()
        XCTAssertFalse(unread.enabledAnswers.contains(.approve))
        XCTAssertFalse(unread.enabledAnswers.contains(.requestChanges))

        let read = try model(reading: reading(.requestChanges))
        XCTAssertTrue(read.enabledAnswers.contains(.approve))
        XCTAssertTrue(read.enabledAnswers.contains(.requestChanges))
    }

    func testUnknownAndRepeatedAnswersAreDropped() throws {
        let m = try model { $0["answers"] = ["merge", "approve", "approve", "leave", "leave"] }

        XCTAssertEqual(offered(m), [.approve, .leave])
    }

    func testAProtectedPRAllowsOnlyLeaveWhateverTheMacSent() throws {
        let everything: Edit = { $0["answers"] = ["request_changes", "approve", "leave"] }
        let cards: [(String, Model)] = [
            ("a protected PR", try model(reading: reading()) { everything(&$0); Fx.setPR(&$0, ["protected": true]) }),
            ("text withheld as protected",
             try model(reading: reading()) { everything(&$0); Fx.setReview(&$0, ["text_withheld": "protected"]) }),
            ("the protected golden", try model("protected", reading: reading(), everything)),
            ("one protected member of a batch",
             try model("batch-3") { Fx.setPR(&$0, 1, ["protected": true]) }),
        ]
        for (name, m) in cards {
            XCTAssertEqual(offered(m), [.leave], name)
            XCTAssertEqual(m.enabledAnswers, [.leave], name)
            XCTAssertFalse(m.canPostHere, name)
        }
    }

    func testWithheldTextRemovesEveryAnswerThatWouldPostIt() throws {
        for word in ["secret", "too_long", "classified"] {
            let changes = try model(reading: reading()) { Fx.setReview(&$0, ["text_withheld": word]) }
            XCTAssertEqual(offered(changes), [.leave], "no approving over a review unread here: \(word)")
            XCTAssertNil(changes.hintLine, word)
            XCTAssertFalse(changes.canPostHere, word)

            let approval = try model(reading: reading(.approve)) {
                approveWithText(&$0)
                Fx.setReview(&$0, ["text_withheld": word])
            }
            XCTAssertEqual(offered(approval), [.leave], word)
            XCTAssertFalse(approval.canPostHere, word)
        }
    }

    func testNothingIsOfferedOnceTheDecisionIsNoLongerOpen() throws {
        for state in ["posting", "posted", "left", "stale", "not_posted", "answered_on_github", "floating"] {
            let m = try model(reading: reading()) { $0["state"] = state }

            XCTAssertEqual(offered(m), [], state)
            XCTAssertEqual(m.enabledAnswers, [], state)
            XCTAssertFalse(m.canPostHere, state)
        }
    }

    func testTheButtonsGoAwayWhileThisPhonesAnswerIsSendingOrAccepted() throws {
        for phase in [Phase.sending, .accepted] {
            XCTAssertEqual(offered(try model(reading: reading(), attempt: attempt(phase))), [], "\(phase)")
        }
    }

    // MARK: - What is enabled

    func testWithTheReviewReadEveryOfferedAnswerIsEnabled() throws {
        let m = try model(reading: reading())

        XCTAssertEqual(m.enabledAnswers, [.requestChanges, .approve, .leave])
        XCTAssertEqual(m.buttons.map(\.isEnabled), [true, true, true])
        XCTAssertNil(m.blockedLine)
        XCTAssertNil(m.hintLine)
        XCTAssertNil(m.statusLine)
    }

    private struct Condition {
        let name: String
        var change: (inout PerriDecisionCardInput) -> Void = { _ in }
        var rehash = true
        var card: (inout [String: Any]) -> Void = { _ in }
        let blocked: String?
    }

    func testEachConditionAloneDisablesEveryAnswerLeaveIncluded() throws {
        let conditions: [Condition] = [
            Condition(name: "no Act", change: { $0.holdsAct = false }, blocked: ReasonPhrases.answerOn(host: "studio")),
            Condition(name: "not accepted", change: { $0.isAccepted = false },
                      blocked: "studio has not accepted this iPhone"),
            Condition(name: "switched off", change: { $0.gate = .switchedOff },
                      blocked: "Perri from devices is off on studio"),
            Condition(name: "no Perri", change: { $0.gate = .perriOff }, blocked: "Perri is not set up on studio"),
            Condition(name: "unknown gate", change: { $0.gate = .unknown }, blocked: ReasonPhrases.answerOn(host: "studio")),
            Condition(name: "away", change: { $0.isAway = true }, blocked: "studio is not reachable"),
            Condition(name: "digest differs", rehash: false, card: { $0["reasoning"] = "Something else." },
                      blocked: "This decision can't be checked here: answer it on studio"),
            Condition(name: "cannot send", change: { $0.canSend = false }, blocked: nil),
        ]
        for c in conditions {
            var changed = input(try Fx.card(rehash: c.rehash, c.card), reading: reading())
            c.change(&changed)

            let m = Model(changed)

            XCTAssertEqual(m.enabledAnswers, [], c.name)
            XCTAssertTrue(m.buttons.allSatisfy { !$0.isEnabled }, c.name)
            if let blocked = c.blocked { XCTAssertEqual(m.blockedLine, blocked, c.name) }
        }
    }

    func testTheFirstReasonThatAppliesIsTheOneSaid() throws {
        var everything = input(try Fx.card(rehash: false) { $0["reasoning"] = "Something else." })
        everything.holdsAct = false
        everything.isAccepted = false
        everything.gate = .switchedOff
        everything.isAway = true

        XCTAssertEqual(Model(everything).blockedLine, ReasonPhrases.answerOn(host: "studio"))
        everything.holdsAct = true
        XCTAssertEqual(Model(everything).blockedLine, "studio has not accepted this iPhone")
        everything.isAccepted = true
        XCTAssertEqual(Model(everything).blockedLine, "Perri from devices is off on studio")
        everything.gate = .open
        XCTAssertEqual(Model(everything).blockedLine, "studio is not reachable")
        everything.isAway = false
        XCTAssertEqual(Model(everything).blockedLine,
                       "This decision can't be checked here: answer it on studio")
    }

    func testAnEndedDecisionSaysNothingAboutWhyItCannotBeAnswered() throws {
        var changed = input(try Fx.card { $0["state"] = "stale" })
        changed.holdsAct = false

        XCTAssertNil(Model(changed).blockedLine)
    }

    func testAnAttemptForThisNonceThatIsStillLiveDisablesEverything() throws {
        let live: [Phase] = [.authenticating, .sending, .accepted,
                             .answeredElsewhere(by: "studio", answer: .approve)]
        for phase in live {
            let m = try model(reading: reading(), attempt: attempt(phase))

            XCTAssertEqual(m.enabledAnswers, [], "\(phase)")
        }
    }

    func testAFailedAttemptOrOneForAnOlderOfferAllowsAnsweringAgain() throws {
        let attempts = [
            attempt(.refused(.rateLimited)), attempt(.expired), attempt(.accepted, nonce: "older-nonce"),
            attempt(.sending, nonce: "older-nonce"),
        ]
        for a in attempts {
            XCTAssertEqual(try model(reading: reading(), attempt: a).enabledAnswers,
                           [.requestChanges, .approve, .leave], "\(a.phase) \(a.nonce)")
        }
    }

    // MARK: - Reading before posting her text

    func testHerTextCannotBePostedUntilItWasReadAsThatKindOfReview() throws {
        let notYet: [(String, PerriReviewReading?)] = [
            ("never opened", nil), ("not read to the end", reading(isRead: false)),
            ("read as an approval", reading(.approve)),
        ]
        for (name, r) in notYet {
            let m = try model(reading: r)

            XCTAssertEqual(m.enabledAnswers, [.leave], "nor can she be approved over: \(name)")
            XCTAssertEqual(m.hintLine, "Read the review to the end to request changes", name)
            XCTAssertTrue(m.canPostHere, name)
        }
    }

    func testAnApprovalCarryingHerTextNeedsItRead() throws {
        for (name, r) in [("never opened", nil), ("unread", reading(.approve, isRead: false)),
                          ("read as changes", reading(.requestChanges))] as [(String, PerriReviewReading?)] {
            let m = try model(reading: r, approveWithText)

            XCTAssertEqual(m.enabledAnswers, [.leave], name)
            XCTAssertEqual(m.hintLine, "Read the review to the end to approve", name)
        }
        let read = try model(reading: reading(.approve), approveWithText)
        XCTAssertEqual(read.enabledAnswers, [.approve, .leave])
        XCTAssertNil(read.hintLine)
    }

    func testWhichAnswersPostHerText() throws {
        let changes = try model()
        XCTAssertTrue(changes.postsText(.requestChanges))
        XCTAssertFalse(changes.postsText(.approve), "approving a request-changes decision posts no text")
        XCTAssertFalse(changes.postsText(.leave))
        XCTAssertTrue(try model("single", approveWithText).postsText(.approve))
        XCTAssertFalse(try model("batch-3").postsText(.approve))
    }

    func testTheReviewDigestToSignIsWhatThatAnswerWouldPost() throws {
        let bare = try XCTUnwrap(try Fx.object("perri-review-digest-bare-approval.json")["digest"] as? String)
        let none = try XCTUnwrap(try Fx.object("perri-review-digest-leave.json")["digest"] as? String)
        let read = "digest-of-what-was-read"

        XCTAssertEqual(try model().reviewDigest(for: .leave), none)
        XCTAssertEqual(try model().reviewDigest(for: .approve), bare)
        XCTAssertEqual(try model(reading: reading()).reviewDigest(for: .approve), bare)
        XCTAssertEqual(try model(reading: reading()).reviewDigest(for: .requestChanges), read)
        XCTAssertNil(try model().reviewDigest(for: .requestChanges))
        XCTAssertNil(try model(reading: reading(.approve)).reviewDigest(for: .requestChanges))

        XCTAssertNil(try model("single", approveWithText).reviewDigest(for: .approve))
        XCTAssertNil(try model(reading: reading(.requestChanges), approveWithText).reviewDigest(for: .approve))
        XCTAssertEqual(try model(reading: reading(.approve), approveWithText).reviewDigest(for: .approve), read)

        XCTAssertEqual(try model("batch-3").reviewDigest(for: .approve), bare)
        XCTAssertEqual(try model("batch-3", reading: reading(.approve)).reviewDigest(for: .approve), bare)
    }

    func testOnlyApprovingAgainstARequestForChangesNeedsConfirmation() throws {
        for word in ["request_changes", "approve", "comment", "discuss"] {
            let m = try model { $0["recommendation"] = word }
            for answer in PerriDecideAnswer.allCases {
                XCTAssertEqual(m.needsConfirmation(answer), word == "request_changes" && answer == .approve,
                               "\(word) \(answer)")
            }
        }
    }

    // MARK: - Whether it can be posted from here

    func testPostingFromHereIgnoresTheReadingTheAttemptAndTheLink() throws {
        var down = input(try Fx.card(), attempt: attempt(.sending))
        down.canSend = false
        down.isAway = true

        XCTAssertTrue(Model(down).canPostHere)
    }

    func testPostingFromHereNeedsActAcceptanceAnOpenGateACheckedCardAndAPostingAnswer() throws {
        let card = try Fx.card()
        var noAct = input(card), notAccepted = input(card), off = input(card)
        noAct.holdsAct = false
        notAccepted.isAccepted = false
        off.gate = .switchedOff

        XCTAssertFalse(Model(noAct).canPostHere)
        XCTAssertFalse(Model(notAccepted).canPostHere)
        XCTAssertFalse(Model(off).canPostHere)
        XCTAssertFalse(Model(input(try Fx.card(rehash: false) { $0["reasoning"] = "Other." })).canPostHere)
        XCTAssertFalse(try model { $0["answers"] = ["leave"] }.canPostHere)
    }

    // MARK: - Face ID words and the Queue row

    func testTheFaceIDPromptNamesWhatWillHappen() throws {
        let single = try model()
        let batch = try model("batch-3")

        XCTAssertEqual(single.promptReason(for: .approve), "Approve web-app #6463 on GitHub")
        XCTAssertEqual(single.promptReason(for: .requestChanges), "Request changes on web-app #6463")
        XCTAssertEqual(single.promptReason(for: .leave), "Leave web-app #6463 for studio")
        XCTAssertEqual(batch.promptReason(for: .approve), "Approve 3 PRs on GitHub")
        XCTAssertEqual(batch.promptReason(for: .leave), "Leave 3 PRs for studio")
    }

    func testTheQueueRowSaysThePRAndTheRecommendation() throws {
        XCTAssertEqual(try model().queueText, "web-app #6463 · Perri recommends Request changes")
        XCTAssertEqual(try model("batch-3").queueText, "3 dependency bumps · Perri recommends Approve all")
    }

    // MARK: - The status line: this phone's attempt

    func testAnOpenCardSaysWhereThisPhonesAnswerIs() throws {
        let cases: [(Phase, PerriDecideAnswer, String?)] = [
            (.authenticating, .approve, nil),
            (.sending, .approve, "Sending…"),
            (.accepted, .leave, "Left for studio"),
            (.accepted, .approve, "Posting…"),
            (.accepted, .requestChanges, "Posting…"),
            (.answeredElsewhere(by: "kobe", answer: .approve), .approve, "Answered on kobe: Approve"),
            (.answeredElsewhere(by: "kobe", answer: .requestChanges), .approve, "Answered on kobe: Request changes"),
            (.answeredElsewhere(by: "kobe", answer: .leave), .approve, "Answered on kobe: Left for studio"),
            (.answeredElsewhere(by: "kobe", answer: .unknown), .approve, "Answered on kobe"),
            (.expired, .approve, "Expired: not sent within 1 minute"),
        ]
        for (phase, answer, line) in cases {
            XCTAssertEqual(try model(attempt: attempt(phase, answer)).statusLine, line, "\(phase) \(answer)")
        }
    }

    func testEveryRefusalIsInWords() throws {
        let cases: [(ActRefusalReason?, String)] = [
            (.decisionChanged, "This decision changed: look again"),
            (.decisionStale, "Changed since Perri read it"),
            (.notOpen, "This decision is no longer open"),
            (.notAnswerable, ReasonPhrases.answerOn(host: "studio")),
            (.perriOff, "Perri from devices is off on studio"),
            (.perriUnavailable, "Perri is not set up on studio"),
            (.notAccepted, "studio has not accepted this iPhone"),
            (.clockSkew, "Check the date and time on iPhone"),
            (.expired, "Expired: not sent within 1 minute"),
            (.rateLimited, "Too many actions, wait a moment"),
            (.mayHaveReached, "It may have reached studio. Check there before answering again."),
            (.focusClosed, "This focus stays on studio."),
            (.hostUnreachable, "studio is not reachable"),
            (.revoked, "Revoked on this device"),
            (nil, "studio could not deliver it"),
        ]
        for (reason, words) in cases {
            XCTAssertEqual(ActCopy.perriDecisionRefusal(reason, host: "studio", device: "iPhone"), words,
                           "\(String(describing: reason))")
            XCTAssertEqual(try model(attempt: attempt(.refused(reason))).statusLine, words,
                           "\(String(describing: reason))")
        }
    }

    func testAnAttemptForAnOlderOfferIsForgottenExceptThatTheDecisionChanged() throws {
        for phase in [Phase.sending, .accepted, .expired, .refused(.rateLimited)] {
            XCTAssertNil(try model(attempt: attempt(phase, nonce: "older-nonce")).statusLine, "\(phase)")
        }
        XCTAssertEqual(try model(attempt: attempt(.refused(.decisionChanged), nonce: "older-nonce")).statusLine,
                       "This decision changed: look again")
    }

    func testAnOpenCardSaysWhyAnEarlierAnswerWasNotPostedWhenItCanBeTriedAgain() throws {
        let cases: [(String, String?)] = [
            ("github_unreachable", "Not posted: GitHub was not reachable from studio · try again"),
            ("rate_limited", "Not posted: GitHub is rate-limiting · try again later"),
            ("identity_changed", "Not posted: The GitHub account changed · try again"),
            ("head_moved", nil),
        ]
        for (word, line) in cases {
            XCTAssertEqual(try model { $0["not_posted"] = word }.statusLine, line, word)
        }
    }

    // MARK: - The status line: ended and posting

    func testAPostingCardSaysWhoIsPosting() throws {
        func status(_ by: [String: Any], device: String = "iPhone", attempt: PerriAnswerAttempt? = nil) throws -> String? {
            try model(device: device, attempt: attempt, ended("posting", by)).statusLine
        }

        XCTAssertEqual(try status(answered("auto", "studio", "approve", at: at742)), "Posting by auto mode…")
        XCTAssertEqual(try status(answered("device", "Rivera iPhone", "approve", at: at742), device: "Rivera iPhone"),
                       "Posting…")
        XCTAssertEqual(try status(answered("device", "studio-phone", "approve", at: at742),
                                  attempt: attempt(.accepted, .approve)), "Posting…")
        XCTAssertEqual(try status(answered("device", "Rivera iPad", "approve", at: at742), device: "Rivera iPhone"),
                       "Answered on Rivera iPad: Approve")
        XCTAssertEqual(try status(answered("mac", "kobe", "request_changes", at: at742)),
                       "Answered on kobe: Request changes")
        XCTAssertEqual(try status(answered("mac", "kobe", "maybe", at: at742)), "Answered on kobe")
    }

    func testAnAcceptedLeaveNeverReadsAsThisPhonesPostWhenTheMacThenPosts() throws {
        for golden in ["single", "batch-3"] {
            let offer = try Fx.card(golden).nonce
            for state in ["posting", "posted"] {
                let m = try model(golden, attempt: attempt(.accepted, .leave, nonce: offer),
                                  ended(state, answered("mac", "studio", "approve", at: at742)))

                XCTAssertEqual(m.statusLine, "Answered on studio: Approve", "\(golden) \(state)")
            }
        }
    }

    func testAPostedCardSaysWhoPostedWhatAndWhen() throws {
        let device = "Rivera iPhone"
        let cases: [(kind: String, name: String, answer: String, line: String)] = [
            ("auto", "studio", "approve", "Approved by auto mode on studio · 7:42 am"),
            ("auto", "studio", "request_changes", "Changes requested by auto mode on studio · 7:42 am"),
            ("device", device, "approve", "Approved from Rivera iPhone · 7:42 am"),
            ("device", device, "request_changes", "Changes requested from Rivera iPhone · 7:42 am"),
            ("device", "Rivera iPad", "approve", "Answered on Rivera iPad: Approve"),
            ("mac", "studio", "request_changes", "Answered on studio: Request changes"),
        ]
        for c in cases {
            let m = try model(device: device, ended("posted", answered(c.kind, c.name, c.answer, at: at742)))

            XCTAssertEqual(m.statusLine, c.line, "\(c.kind) \(c.name) \(c.answer)")
        }
    }

    func testAPostedBatchFromThisPhoneCountsItsPRs() throws {
        let m = try model("batch-3", device: "Rivera iPhone",
                          ended("posted", answered("device", "Rivera iPhone", "approve", at: at742)))

        XCTAssertEqual(m.statusLine, "Approved 3 PRs from Rivera iPhone")
    }

    func testAnotherDaysTimeCarriesItsDateInThePhonesTimeZone() throws {
        let yesterday = answered("auto", "studio", "approve", at: yesterday742)
        XCTAssertEqual(try model("single", ended("posted", yesterday)).statusLine,
                       "Approved by auto mode on studio · Dec 28, 7:42 am")

        let today = answered("auto", "studio", "approve", at: at742)
        XCTAssertEqual(try model(timeZone: tokyo, ended("posted", today)).statusLine,
                       "Approved by auto mode on studio · Dec 29, 10:42 pm")
    }

    func testAnAnswerOnGitHubStaleLeftAndUnknownStates() throws {
        let cases: [(state: String, answer: String?, line: String)] = [
            ("answered_on_github", "approve", "Answered on GitHub: Approve"),
            ("answered_on_github", "request_changes", "Answered on GitHub: Request changes"),
            ("answered_on_github", "maybe", "Answered on GitHub"),
            ("stale", nil, "Changed since Perri read it"),
            ("left", nil, "Left for studio"),
            ("floating", nil, ReasonPhrases.answerOn(host: "studio")),
        ]
        for c in cases {
            let by = c.answer.map { answered("github", "studio", $0, at: at742) }

            XCTAssertEqual(try model("single", ended(c.state, by)).statusLine, c.line, "\(c.state) \(c.answer ?? "-")")
        }
    }

    private let notPostedReasons: [(Any, String)] = [
        ("head_moved", "Changed on GitHub since Perri read it"),
        ("pr_closed", "The PR is closed"),
        ("own_pr", "This is your own PR"),
        ("anchor_gone", "A commented line is no longer in the diff: answer it on studio"),
        ("github_refused", "GitHub refused it"),
        ("outcome_unknown", "Check it on GitHub: it may have been posted"),
        ("github_unreachable", "GitHub was not reachable from studio"),
        ("rate_limited", "GitHub is rate-limiting"),
        ("turned_off", "Auto mode was turned off"),
        ("ci_not_green", "Checks are not green"),
        ("identity_changed", "The GitHub account changed"),
        ("solar_flare", "Not posted"),
        (NSNull(), "Not posted"),
    ]

    func testASingleCardThatWasNotPostedSaysWhyWhoeverAnswered() throws {
        for (word, words) in notPostedReasons {
            for kind in ["device", "mac", "auto"] {
                let m = try model {
                    ended("not_posted", answered(kind, "kobe", "approve", at: at742))(&$0)
                    $0["not_posted"] = word
                }

                XCTAssertEqual(m.statusLine, words, "\(word) by \(kind)")
            }
        }
    }

    func testABatchThatWasNotPostedSaysSomeMayHaveBeenApproved() throws {
        for (word, words) in notPostedReasons {
            let m = try model("batch-3") {
                ended("not_posted", answered("device", "kobe", "approve", at: at742))(&$0)
                $0["not_posted"] = word
            }

            XCTAssertEqual(m.statusLine,
                           "Not all 3 PRs were approved · \(words) · Check them on GitHub: some may have been approved",
                           "\(word)")
        }
    }

    func testWhenAutoModeBeatThisPhoneTheCardSaysSo() throws {
        for state in ["posting", "posted"] {
            let m = try model(attempt: attempt(.answeredElsewhere(by: "studio", answer: .approve), .requestChanges),
                              ended(state, answered("auto", "studio", "approve", at: at742)))

            XCTAssertEqual(m.statusLine, "Answered by auto mode on studio: Approve", state)
        }
    }

    // MARK: - Which cards are listed

    private func listed(_ id: String, _ state: String = "open", offered: Int64 = 0,
                        answeredAt: Int64? = nil, recommendation: String = "approve") throws -> PerriDeviceDecisionCard {
        try Fx.card {
            $0["id"] = id
            $0["state"] = state
            $0["offered_at_ms"] = offered
            $0["recommendation"] = recommendation
            if let answeredAt { $0["answered"] = answered("mac", "studio", "approve", at: answeredAt) }
        }
    }

    private func shown(_ cards: [PerriDeviceDecisionCard], updatedAtMs: Int64? = nil) -> [String] {
        PerriDecisionList.shown(cards, updatedAtMs: updatedAtMs ?? nowMs, now: date(nowMs)).map(\.id)
    }

    func testOpenCardsComeOldestFirstThenPostingThenEndedInTheMacsOrder() throws {
        let cards = [
            try listed("ended-a", "posted", offered: 1, answeredAt: nowMs - 2 * hour),
            try listed("open-new", offered: 30),
            try listed("posting", "posting", offered: 2, answeredAt: nowMs),
            try listed("ended-b", "stale", offered: 0),
            try listed("open-old", offered: 10),
            try listed("ended-c", "not_posted", offered: 3, answeredAt: nowMs - hour),
            try listed("ended-d", "answered_on_github", offered: 4, answeredAt: nowMs - 3 * hour),
        ]

        XCTAssertEqual(shown(cards),
                       ["open-old", "open-new", "posting", "ended-a", "ended-b", "ended-c", "ended-d"])
    }

    func testLeftCardsAndSkipRecommendationsAreNeverListed() throws {
        let cards = [
            try listed("left", "left", answeredAt: nowMs),
            try listed("skip", recommendation: "skip"),
            try listed("kept"),
        ]

        XCTAssertEqual(shown(cards), ["kept"])
    }

    func testAnEndedCardIsDroppedADayAfterItsAnswer() throws {
        let cards = [
            try listed("recent", "posted", answeredAt: nowMs - 24 * hour + 60_000),
            try listed("old", "posted", answeredAt: nowMs - 24 * hour - 60_000),
            try listed("still-open", offered: nowMs - 72 * hour),
        ]

        XCTAssertEqual(shown(cards), ["still-open", "recent"])
    }

    func testAnEndedCardWithNoAnswerTimeAgesFromTheFramesTime() throws {
        let cards = [try listed("stale", "stale")]

        XCTAssertEqual(shown(cards, updatedAtMs: nowMs - 23 * hour), ["stale"])
        XCTAssertEqual(shown(cards, updatedAtMs: nowMs - 25 * hour), [])
    }

    // MARK: - What is done, and folds away

    private let doneStates: [(PerriDeviceDecisionState, String)] = [
        (.posted, "posted"), (.answeredOnGithub, "answered_on_github"), (.stale, "stale"),
    ]
    private let notDoneStates: [(PerriDeviceDecisionState, String)] = [
        (.open, "open"), (.posting, "posting"), (.notPosted, "not_posted"), (.left, "left"), (.unknown, "unknown"),
    ]

    func testPostedAnsweredOnGithubAndStaleDecisionsAreDone() {
        for (state, word) in doneStates {
            XCTAssertTrue(PerriDecisionFold.isDone(state), word)
            XCTAssertTrue(PerriDecisionFold.isDone(stateWord: word), word)
        }
    }

    func testDecisionsThatStillWantSomethingAreNotDone() {
        for (state, word) in notDoneStates {
            XCTAssertFalse(PerriDecisionFold.isDone(state), word)
            XCTAssertFalse(PerriDecisionFold.isDone(stateWord: word), word)
        }
    }

    func testAStateWordThisBuildDoesNotKnowIsNotDone() {
        for word in ["floating", "", "Posted", "answeredOnGithub"] {
            XCTAssertFalse(PerriDecisionFold.isDone(stateWord: word), word)
        }
    }

    func testACardIsDoneExactlyWhenItsStateIs() throws {
        for (_, word) in doneStates {
            XCTAssertTrue(try model { $0["state"] = word }.isDone, word)
        }
        for word in notDoneStates.map(\.1) + ["floating"] {
            XCTAssertFalse(try model { $0["state"] = word }.isDone, word)
        }
    }

    func testAFinishedCardStaysWhileThisPhonesAnswerForItIsUnresolved() throws {
        let unresolved: [Phase] = [.authenticating, .sending, .refused(.rateLimited), .refused(nil), .expired]
        for (_, word) in doneStates {
            for phase in unresolved {
                XCTAssertFalse(try model(attempt: attempt(phase)) { $0["state"] = word }.isDone, "\(word) \(phase)")
            }
        }
    }

    func testAFinishedCardFoldsOnceThisPhonesAnswerIsResolved() throws {
        let resolved: [Phase] = [.accepted, .answeredElsewhere(by: "studio", answer: .approve)]
        for (_, word) in doneStates {
            for phase in resolved {
                XCTAssertTrue(try model(attempt: attempt(phase)) { $0["state"] = word }.isDone, "\(word) \(phase)")
            }
        }
    }

    func testAnAttemptForAnOlderOfferDoesNotKeepAFinishedCardOut() throws {
        let phases: [Phase] = [.authenticating, .sending, .refused(.rateLimited), .expired]
        for phase in phases {
            let m = try model(attempt: attempt(phase, nonce: "older-nonce")) { $0["state"] = "posted" }

            XCTAssertTrue(m.isDone, "\(phase)")
        }
    }

    func testAnUnfinishedCardIsNeverDoneWhateverThisPhoneDid() throws {
        let phases: [Phase] = [.accepted, .answeredElsewhere(by: "studio", answer: .approve)]
        for (_, word) in notDoneStates {
            for phase in phases {
                XCTAssertFalse(try model(attempt: attempt(phase)) { $0["state"] = word }.isDone, "\(word) \(phase)")
            }
        }
    }
}
