// NostromoKit — PerriAnswerStoreTests.swift
//
// The review sheet and its text, and the same answering through `DaemonStore`. What these guard:
//   * the text is asked for when the sheet opens, taken only from that Mac for that decision while it is
//     open, and held nowhere else;
//   * an answer that posts text waits until the end of it was on screen for a second;
//   * closing drops the text and keeps what was read; losing Act, acceptance or a wipe drops both;
//   * the store lists a personal Mac's decisions, never a work Mac's, and never puts review text on disk.
//
// The read gate uses the rig's hand-moved clock. `DaemonStore` builds its own clock, so the one test there
// that reads a review waits a real second.

import Combine
import XCTest
import CryptoKit
import LocalAuthentication
@testable import NostromoKit

@MainActor
final class PerriAnswerStoreTests: XCTestCase {

    private typealias State = PerriAnswerStore.ReviewState

    private var id: String { PerriAnswerFixture.decisionId }

    private func changes() async throws -> PerriAnswerSetup {
        let setup = await PerriAnswerSetup()
        setup.put(try PerriAnswerFixture.card())
        return setup
    }

    private func shown() throws -> State {
        .shown(try XCTUnwrap(PerriReviewRendering(try PerriAnswerFixture.text())))
    }

    private func isRead(_ setup: PerriAnswerSetup) throws -> Bool {
        try setup.model().input.reading?.isRead == true
    }

    private func open(_ setup: PerriAnswerSetup) {
        setup.answers.openReview(host: "mac-b", decisionId: id)
    }

    private func textFrame(_ edit: (inout [String: Any]) -> Void) throws -> [String: Any] {
        var frame = try PerriAnswerFixture.textFrame()
        edit(&frame)
        return frame
    }

    private func editedReview(_ edit: (inout [String: Any]) -> Void) throws -> [String: Any] {
        var frame = try PerriAnswerFixture.textFrame()
        var review = try XCTUnwrap(frame["review"] as? [String: Any])
        edit(&review)
        frame["review"] = review
        return frame
    }

    // MARK: - Asking for the text

    func testOpeningAReviewNeverPublishesNoReview() async throws {
        let setup = try await changes()
        var published: [Bool] = []
        let watch = setup.answers.$review.dropFirst().sink { published.append($0 == nil) }
        defer { watch.cancel() }

        open(setup)
        open(setup)

        XCTAssertFalse(published.isEmpty)
        XCTAssertFalse(published.contains(true), "the tab takes the sheet down on a nil review")
    }

    func testOpeningTheSheetAsksForThatDecisionsTextOnceWithNoFaceID() async throws {
        let setup = try await changes()

        open(setup)

        XCTAssertEqual(setup.answers.review?.host, "mac-b")
        XCTAssertEqual(setup.answers.review?.decisionId, id)
        XCTAssertEqual(setup.answers.review?.state, .loading)
        XCTAssertEqual(setup.reads.count, 1)
        XCTAssertEqual(Set((setup.reads.first ?? [:]).keys), ["type", "host", "decision_id"])
        XCTAssertEqual(setup.reads.first?["host"] as? String, "mac-b")
        XCTAssertEqual(setup.reads.first?["decision_id"] as? String, id)
        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
    }

    func testTheMacsTextIsShown() async throws {
        let setup = try await changes()

        try await setup.openWithText()

        XCTAssertEqual(setup.answers.review?.state, try shown())
    }

    func testTextFromAnotherMacOrForAnotherDecisionIsIgnored() async throws {
        let setup = try await changes()
        open(setup)

        try await setup.deliver(try textFrame { $0["host"] = "air" })
        try await setup.deliver(try textFrame { $0["decision_id"] = "ZyXwVuTsRqPoNmLkJiHgFe" })
        XCTAssertEqual(setup.answers.review?.state, .loading)

        try await setup.deliver(try PerriAnswerFixture.textFrame())
        XCTAssertEqual(setup.answers.review?.state, try shown())
    }

    func testTextThatArrivesWithNoSheetOpenIsDropped() async throws {
        let setup = try await changes()

        try await setup.deliver(try PerriAnswerFixture.textFrame())
        XCTAssertNil(setup.answers.review)

        open(setup)
        setup.answers.closeReview()
        try await setup.deliver(try PerriAnswerFixture.textFrame())
        XCTAssertNil(setup.answers.review)
        XCTAssertNil(try setup.model().input.reading)
    }

    func testWithheldTextSaysWhy() async throws {
        let golden = try PerriAnswerFixture.object("server-perri-review-text-withheld.json")
        let cases: [(String, PerriDeviceReviewWithheld)] = [
            ("protected", .protected), ("secret", .secret), ("too_long", .tooLong), ("not_open", .notOpen),
            ("perri_off", .perriOff), ("not_accepted", .notAccepted),
        ]
        for (name, reason) in cases {
            let setup = try await changes()
            open(setup)

            try await setup.deliver(try XCTUnwrap(golden[name] as? [String: Any], name))

            XCTAssertEqual(setup.answers.review?.state, .withheld(reason), name)
        }
    }

    func testWordsThisBuildDoesNotKnowWithholdTheText() async throws {
        let cases: [(String, [String: Any])] = [
            ("an unknown reason", try textFrame { $0["review"] = NSNull(); $0["withheld"] = "new_reason" }),
            ("neither text nor reason", try textFrame { $0["review"] = NSNull(); $0["withheld"] = NSNull() }),
            ("an unknown event", try editedReview { $0["event"] = "dismiss" }),
            ("an unknown side", try editedReview {
                var comments = ($0["comments"] as? [[String: Any]]) ?? []
                comments[0]["side"] = "middle"
                $0["comments"] = comments
            }),
        ]
        for (name, frame) in cases {
            let setup = try await changes()
            open(setup)

            try await setup.deliver(frame)

            XCTAssertEqual(setup.answers.review?.state, .withheld(.unknown), name)
        }
    }

    private func unavailableFrame(_ host: String) -> [String: Any] {
        ["type": "host_unavailable", "host": host, "reason": "not_connected"]
    }

    func testAMacThatCannotBeReachedMakesTheTextUnavailableAndRetryAsksAgain() async throws {
        let setup = try await changes()
        open(setup)

        try await setup.deliver(unavailableFrame("air"))
        XCTAssertEqual(setup.answers.review?.state, .loading, "another Mac")
        try await setup.deliver(unavailableFrame("mac-b"))
        XCTAssertEqual(setup.answers.review?.state, .unavailable)

        setup.answers.retryReview()

        XCTAssertEqual(setup.answers.review?.state, .loading)
        XCTAssertEqual(setup.reads.count, 2)
        try await setup.deliver(try PerriAnswerFixture.textFrame())
        XCTAssertEqual(setup.answers.review?.state, try shown())
    }

    func testFifteenSecondsOfSilenceIsUnavailable() async throws {
        XCTAssertEqual(PerriAnswerStore.reviewWindow, .seconds(15))
        let setup = try await changes()
        open(setup)

        setup.pass(seconds: 14)
        XCTAssertEqual(setup.answers.review?.state, .loading)
        setup.pass(seconds: 2)

        XCTAssertEqual(setup.answers.review?.state, .unavailable)
        XCTAssertEqual(setup.reads.count, 1, "it is not asked again by itself")
    }

    func testAShownTextIsLeftAloneByTheTimer() async throws {
        let setup = try await changes()
        try await setup.openWithText()

        setup.pass(seconds: 60)

        XCTAssertEqual(setup.answers.review?.state, try shown())
    }

    // MARK: - The read gate

    func testAnAnswerThatPostsTheTextWaitsForItsEndToBeOnScreenForASecond() async throws {
        let setup = try await changes()
        try await setup.openWithText()
        XCTAssertFalse(try isRead(setup))
        XCTAssertFalse(try setup.model().enabledAnswers.contains(.requestChanges))

        setup.answers.reviewGeometryReported()
        setup.pass(seconds: 30)
        XCTAssertFalse(try isRead(setup), "the end was never on screen")

        setup.answers.reviewEndMoved(visible: true)
        setup.pass(milliseconds: 900)
        XCTAssertFalse(try isRead(setup))
        setup.pass(milliseconds: 100)

        XCTAssertTrue(try isRead(setup))
        XCTAssertTrue(try setup.model().enabledAnswers.contains(.requestChanges))
    }

    func testScrollingAwayBeforeTheSecondIsUpStartsItAgain() async throws {
        let setup = try await changes()
        try await setup.openWithText()
        setup.answers.reviewEndMoved(visible: true)
        setup.pass(milliseconds: 600)
        setup.answers.reviewEndMoved(visible: false)
        setup.pass(seconds: 5)
        XCTAssertFalse(try isRead(setup))

        setup.answers.reviewEndMoved(visible: true)
        setup.pass(milliseconds: 600)
        XCTAssertFalse(try isRead(setup))
        setup.pass(milliseconds: 400)

        XCTAssertTrue(try isRead(setup))
    }

    func testAnInterruptionBeforeTheSecondIsUpDropsIt() async throws {
        let setup = try await changes()
        try await setup.openWithText()
        setup.answers.reviewEndMoved(visible: true)
        setup.pass(milliseconds: 600)

        setup.answers.reviewInterrupted()
        setup.pass(seconds: 30)
        XCTAssertFalse(try isRead(setup))

        setup.answers.reviewEndMoved(visible: true)
        setup.pass(seconds: 1)
        XCTAssertTrue(try isRead(setup))
    }

    func testClosingBeforeTheSecondIsUpLeavesItUnread() async throws {
        let setup = try await changes()
        try await setup.openWithText()
        setup.answers.reviewEndMoved(visible: true)
        setup.pass(milliseconds: 600)

        setup.answers.closeReview()
        setup.pass(seconds: 30)

        XCTAssertFalse(try isRead(setup))
    }

    func testWhereTheEndCannotBeSeenTheLastPageOfThePagedReaderCounts() async throws {
        let setup = try await changes()
        try await setup.openWithText()
        XCTAssertEqual(setup.answers.reviewMode, .scroll)

        setup.pass(seconds: 1)
        XCTAssertEqual(setup.answers.reviewMode, .paged)
        setup.pass(seconds: 30)
        XCTAssertFalse(try isRead(setup))

        setup.answers.reviewLastPageShown()
        setup.pass(seconds: 1)

        XCTAssertTrue(try isRead(setup))
    }

    // MARK: - What was read, afterwards

    func testClosingTheSheetDropsTheTextAndKeepsWhatWasRead() async throws {
        let setup = try await changes()
        try await setup.openWithText()
        setup.readToEnd()

        setup.answers.closeReview()

        XCTAssertNil(setup.answers.review)
        let reading = try XCTUnwrap(try setup.model().input.reading)
        XCTAssertEqual(reading, PerriReviewReading(
            event: .requestChanges, digest: PerriAnswerFixture.reviewDigest(try PerriAnswerFixture.text()),
            isRead: true))
        try await setup.send(.requestChanges)
    }

    private func reoffer(_ setup: PerriAnswerSetup) throws {
        setup.put(try PerriAnswerFixture.card { $0["nonce"] = PerriAnswerFixture.otherNonce })
        setup.answers.noteProjection(host: "mac-b")
    }

    func testAReofferWhileTheSheetIsOpenAsksForTheTextAgainAndTheSameTextStaysRead() async throws {
        let setup = try await changes()
        try await setup.openWithText()
        setup.readToEnd()

        try reoffer(setup)

        XCTAssertEqual(setup.reads.count, 2)
        try await setup.deliver(try PerriAnswerFixture.textFrame())
        XCTAssertEqual(setup.answers.review?.state, try shown())
        XCTAssertTrue(try isRead(setup))
    }

    /// The end has been on screen for less than a second when the sheet goes back to loading.
    private func partlyRead() async throws -> PerriAnswerSetup {
        let setup = try await changes()
        try await setup.openWithText()
        setup.answers.reviewGeometryReported()
        setup.answers.reviewEndMoved(visible: true)
        setup.pass(milliseconds: 600)
        return setup
    }

    private func assertUnread(_ setup: PerriAnswerSetup, _ message: String,
                              file: StaticString = #filePath, line: UInt = #line) throws {
        XCTAssertFalse(try isRead(setup), message, file: file, line: line)
        XCTAssertFalse(try setup.model().enabledAnswers.contains(.requestChanges), message, file: file, line: line)
    }

    /// The same text is back on screen: it takes a whole new second with its end reported visible.
    private func assertNeedsAFreshSecond(_ setup: PerriAnswerSetup,
                                         file: StaticString = #filePath, line: UInt = #line) async throws {
        try await setup.deliver(try PerriAnswerFixture.textFrame())
        XCTAssertEqual(setup.answers.review?.state, try shown(), file: file, line: line)
        try assertUnread(setup, "as it arrives", file: file, line: line)
        setup.pass(seconds: 5)
        try assertUnread(setup, "its end was not reported", file: file, line: line)

        setup.answers.reviewEndMoved(visible: true)
        setup.pass(milliseconds: 900)
        try assertUnread(setup, "900 ms", file: file, line: line)
        setup.pass(milliseconds: 100)
        XCTAssertTrue(try isRead(setup), file: file, line: line)
    }

    func testTimeSpentLoadingAfterAReofferDoesNotCountAsReading() async throws {
        let setup = try await partlyRead()

        try reoffer(setup)
        XCTAssertEqual(setup.answers.review?.state, .loading)
        setup.pass(seconds: 1)

        try assertUnread(setup, "behind the spinner")
        try await assertNeedsAFreshSecond(setup)
    }

    func testChangedReviewFactsWithTheSameTextDoNotKeepThePartOfASecond() async throws {
        let setup = try await partlyRead()

        setup.put(try PerriAnswerFixture.card {
            $0["review"] = PerriAnswerFixture.review(event: "request_changes", hasText: true, comments: 3)
        })
        setup.answers.noteProjection(host: "mac-b")
        XCTAssertEqual(setup.answers.review?.state, .loading)
        setup.pass(seconds: 1)

        try await assertNeedsAFreshSecond(setup)
    }

    func testClosingTheSheetWhileItLoadsAgainDoesNotLetTheSecondRunOn() async throws {
        let setup = try await partlyRead()

        try reoffer(setup)
        setup.answers.closeReview()
        setup.pass(seconds: 30)

        try assertUnread(setup, "closed while loading")
        open(setup)
        try await assertNeedsAFreshSecond(setup)
    }

    func testADecisionLeftElsewhereWhileTheSheetIsOpenOnItDropsTheText() async throws {
        for kind in ["mac", "device"] {
            let setup = try await changes()
            try await setup.openWithText()

            setup.put(try PerriAnswerFixture.card {
                $0["state"] = "left"
                $0["answers"] = [String]()
                $0["answered"] = ["by": ["kind": kind, "name": "kobe"], "answer": "leave", "at_ms": 1] as [String: Any]
            })
            setup.answers.noteProjection(host: "mac-b")

            XCTAssertEqual(setup.answers.review?.state, .withheld(.notOpen), kind)
        }
    }

    func testAReofferWithOtherTextStartsUnread() async throws {
        let setup = try await changes()
        try await setup.openWithText()
        setup.readToEnd()
        XCTAssertTrue(try isRead(setup))

        try reoffer(setup)
        try await setup.deliver(try editedReview { $0["body"] = "A different draft." })

        XCTAssertFalse(try isRead(setup))
        XCTAssertFalse(try setup.model().enabledAnswers.contains(.requestChanges))
    }

    func testAReadingMadeForOtherReviewFactsIsNotUsed() async throws {
        let facts: [(String, [String: Any])] = [
            ("event", PerriAnswerFixture.review(event: "approve", hasText: true, comments: 2)),
            ("has_text", PerriAnswerFixture.review(event: "request_changes", hasText: false, comments: 2)),
            ("comment_count", PerriAnswerFixture.review(event: "request_changes", hasText: true, comments: 3)),
            ("text_withheld", PerriAnswerFixture.review(event: "request_changes", hasText: true, comments: 2,
                                                        withheld: "secret")),
        ]
        for (name, review) in facts {
            let setup = try await changes()
            try await setup.read()
            XCTAssertTrue(try isRead(setup))

            setup.put(try PerriAnswerFixture.card { $0["review"] = review })
            setup.answers.noteProjection(host: "mac-b")

            XCTAssertNil(try setup.model().input.reading, name)
        }
    }

    func testChangedReviewFactsWhileTheSheetIsOpenAskForTheTextAgain() async throws {
        let setup = try await changes()
        try await setup.openWithText()

        setup.put(try PerriAnswerFixture.card {
            $0["review"] = PerriAnswerFixture.review(event: "request_changes", hasText: true, comments: 3)
        })
        setup.answers.noteProjection(host: "mac-b")

        XCTAssertEqual(setup.reads.count, 2)
    }

    // MARK: - What takes it all away

    private func assertDropped(_ setup: PerriAnswerSetup, _ message: String) async throws {
        await actPump()
        XCTAssertNil(setup.answers.review, message)
        XCTAssertNil(try setup.model().input.reading, message)
        try await setup.deliver(try PerriAnswerFixture.textFrame())
        XCTAssertNil(setup.answers.review, "\(message): a late frame")
        XCTAssertNil(try setup.model().input.reading, "\(message): a late frame")
    }

    private func readAndReopen() async throws -> PerriAnswerSetup {
        let setup = try await changes()
        try await setup.read()
        try await setup.openWithText()
        XCTAssertTrue(try isRead(setup))
        return setup
    }

    func testLosingActDropsTheTextAndWhatWasRead() async throws {
        let setup = try await readAndReopen()

        setup.rig.feedState(tier: .watch, keyId: setup.rig.keyId)

        try await assertDropped(setup, "tier withdrawn")
    }

    func testAMacThatStopsAcceptingThisPhoneDropsItsTextAndWhatWasRead() async throws {
        let setup = try await readAndReopen()

        setup.rig.feedState(tier: .act, keyId: setup.rig.keyId, hostsAccepted: ["air"])

        try await assertDropped(setup, "no longer accepted")
    }

    func testAWipeDropsTheTextAndWhatWasRead() async throws {
        let setup = try await readAndReopen()

        setup.answers.wipe()

        try await assertDropped(setup, "wiped")
    }

    // MARK: - Through the store

    private struct StoreRig {
        let store: DaemonStore
        let transport: ActFakeTransport
        let authenticator: FakeAuthenticator
        let keyId: String
        let suite: String
        let defaults: UserDefaults

        @MainActor var decides: [[String: Any]] { transport.sends("device_act_perri_decide") }
    }

    private func makeStoreRig(cache: ContentCache? = nil,
                              hosts: [(name: String, egress: String)] = [("mac-b", "personal")]) async throws
        -> StoreRig {
        let suite = "PerriAnswerStoreTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        let transport = ActFakeTransport()
        transport.primaryHostName = "studio"
        let key = P256.Signing.PrivateKey()
        let authenticator = FakeAuthenticator()
        let credential = DeviceCredential(token: "tok_test", deviceId: "dev_0000000000000000000000",
                                          serverId: "srv-1", name: PerriAnswerFixture.device)
        let store = DaemonStore(client: transport, cache: cache, chatCache: nil, scopeDefaults: defaults,
                                actKeyStore: SoftwareActKeyStore(key: key), actAuthenticator: authenticator,
                                actCredential: { credential }, now: { PerriAnswerFixture.now })
        store.scenePhaseChanged(to: .active)
        await actPump()
        let rig = StoreRig(store: store, transport: transport, authenticator: authenticator,
                           keyId: ActFingerprint.keyId(key.publicKey.x963Representation),
                           suite: suite, defaults: defaults)
        try await send(rig, ["type": "hosts", "hosts": hosts.map { ["name": $0.name, "egress": $0.egress] }])
        transport.frames.send(HostedServerMsg(host: nil, msg: .deviceActState(
            DeviceActStateWire(tier: .act, keyId: rig.keyId, hostsAccepted: hosts.map(\.name),
                               serverTimeMs: ActRig.serverTimeMs, alert: nil))))
        await actPump()
        return rig
    }

    private func send(_ rig: StoreRig, _ object: [String: Any]) async throws {
        rig.transport.frames.send(try PerriAnswerFixture.hosted(object))
        await actPump()
    }

    private func project(_ rig: StoreRig, _ cards: [[String: Any]], host: String = "mac-b") async throws {
        try await send(rig, ["type": "perri_device_state", "host": host, "gate": "open", "queue_count": 3,
                             "run": NSNull(), "decisions": cards, "updated_at_ms": 1_795_000_000_500])
    }

    private func storeCards(_ rig: StoreRig) -> [PerriDecisionCardModel] {
        rig.store.perriDecisionCards(host: "mac-b")
    }

    /// Answers through the store and waits until it is on the wire; returns the action id.
    private func storeSend(_ rig: StoreRig, _ answer: PerriDecideAnswer) async throws -> String {
        let before = rig.decides.count
        let card = try XCTUnwrap(storeCards(rig).first)
        XCTAssertEqual(rig.store.perriAnswerStore.answer(answer, on: card), .started)
        await actEventually("the answer is sent") { rig.decides.count == before + 1 }
        let proof = try XCTUnwrap(rig.decides.last?["proof"] as? [String: Any])
        return try XCTUnwrap(proof["action_id"] as? String)
    }

    private func answered(_ rig: StoreRig, _ actionId: String, choice: String) async {
        rig.transport.frames.send(actResultFrame(actionId, .answered, host: "mac-b",
                                                 by: PerriAnswerFixture.device, choice: choice))
        await actPump()
    }

    private func batch(_ edit: (inout [String: Any]) -> Void = { _ in }) throws -> [String: Any] {
        try PerriAnswerFixture.cardObject(2, edit)
    }

    private func ended(_ card: [String: Any], state: String, answer: String) -> [String: Any] {
        var card = card
        card["state"] = state
        card["answers"] = [String]()
        card["answered"] = ["by": ["kind": "device", "name": PerriAnswerFixture.device], "answer": answer,
                            "at_ms": 1_795_000_090_000] as [String: Any]
        return card
    }

    func testAPersonalMacsDecisionsAreListedAndCanBeAnsweredHere() async throws {
        let rig = try await makeStoreRig()
        XCTAssertTrue(storeCards(rig).isEmpty)

        try await project(rig, [try PerriAnswerFixture.cardObject()])

        XCTAssertEqual(storeCards(rig).count, 1)
        let card = try XCTUnwrap(storeCards(rig).first)
        XCTAssertEqual(card.host, "mac-b")
        XCTAssertTrue(card.enabledAnswers.contains(.leave))
        XCTAssertTrue(card.canPostHere)
    }

    func testAWorkMacHasNoDecisions() async throws {
        let rig = try await makeStoreRig(hosts: [("mac-b", "personal"), ("kobe", "work")])
        try await project(rig, [try PerriAnswerFixture.cardObject()])
        try await project(rig, [try PerriAnswerFixture.cardObject()], host: "kobe")

        XCTAssertEqual(storeCards(rig).count, 1, "the barrier: the personal Mac's arrived")
        XCTAssertTrue(rig.store.perriDecisionCards(host: "kobe").isEmpty)
        XCTAssertEqual(rig.store.perriDecisionRows(primaryName: "studio").map(\.host), ["mac-b"])
    }

    func testTheQueueHoldsTheDecisionAndTheBadgesRowsIgnoreTheScope() async throws {
        let rig = try await makeStoreRig(hosts: [("mac-b", "personal"), ("kobe", "work")])
        try await project(rig, [try PerriAnswerFixture.cardObject()])
        func perri(_ rows: [MergedQueueRow]) -> [String] { rows.filter { $0.kind == .perriDecision }.map(\.id) }
        let expected = ["mac-b|perri|\(id)"]
        XCTAssertEqual(perri(rig.store.mergedQueue(primaryName: "studio")), expected)

        rig.store.selectScope(.work)

        XCTAssertTrue(perri(rig.store.mergedQueue(primaryName: "studio")).isEmpty)
        XCTAssertEqual(perri(rig.store.perriDecisionRows(primaryName: "studio")), expected)
    }

    func testALeaveThatIsAcceptedThenLeftTakesTheCardAway() async throws {
        let rig = try await makeStoreRig()
        let card = try PerriAnswerFixture.cardObject()
        try await project(rig, [card])

        let actionId = try await storeSend(rig, .leave)
        await answered(rig, actionId, choice: "leave")
        XCTAssertEqual(storeCards(rig).first?.statusLine, "Left for mac-b")
        try await project(rig, [ended(card, state: "left", answer: "leave")])

        XCTAssertTrue(storeCards(rig).isEmpty)
        XCTAssertTrue(rig.store.perriDecisionRows(primaryName: "studio").isEmpty)
    }

    func testAnApprovalGoesFromPostingToPosted() async throws {
        let rig = try await makeStoreRig()
        let card = try batch()
        try await project(rig, [card])

        let actionId = try await storeSend(rig, .approve)
        await answered(rig, actionId, choice: "approve")
        XCTAssertEqual(storeCards(rig).first?.statusLine, "Posting…")
        try await project(rig, [ended(card, state: "posting", answer: "approve")])
        XCTAssertEqual(storeCards(rig).first?.statusLine, "Posting…")
        try await project(rig, [ended(card, state: "posted", answer: "approve")])

        XCTAssertEqual(storeCards(rig).first?.statusLine, "Approved 3 PRs from \(PerriAnswerFixture.device)")
        XCTAssertEqual(storeCards(rig).first?.enabledAnswers, [])
    }

    func testAReofferAfterAPassingFailureEnablesAgainAndNeedsANewSignature() async throws {
        let rig = try await makeStoreRig()
        try await project(rig, [try batch()])
        let first = try await storeSend(rig, .approve)
        await answered(rig, first, choice: "approve")

        try await project(rig, [try batch {
            $0["nonce"] = PerriAnswerFixture.otherNonce
            $0["not_posted"] = "github_unreachable"
        }])

        let again = try XCTUnwrap(storeCards(rig).first)
        XCTAssertTrue(again.enabledAnswers.contains(.approve))
        let second = try await storeSend(rig, .approve)
        XCTAssertNotEqual(second, first)
        XCTAssertEqual(rig.decides.last?["nonce"] as? String, PerriAnswerFixture.otherNonce)
        XCTAssertEqual(rig.authenticator.callCount, 2)
    }

    func testRequestChangesThroughTheStoreAfterReadingTheReview() async throws {
        let rig = try await makeStoreRig()
        try await project(rig, [try PerriAnswerFixture.cardObject()])
        let answers = rig.store.perriAnswerStore
        answers.openReview(host: "mac-b", decisionId: id)
        try await send(rig, try PerriAnswerFixture.textFrame())
        answers.reviewGeometryReported()
        answers.reviewEndMoved(visible: true)
        XCTAssertFalse(try XCTUnwrap(storeCards(rig).first).enabledAnswers.contains(.requestChanges))
        await actEventually("the text is read", timeout: 5) {
            answers.checkTimeouts()
            return self.storeCards(rig).first?.enabledAnswers.contains(.requestChanges) == true
        }
        answers.closeReview()

        _ = try await storeSend(rig, .requestChanges)

        XCTAssertEqual(rig.decides.last?["review_digest"] as? String,
                       PerriAnswerFixture.reviewDigest(try PerriAnswerFixture.text()))
    }

    func testAWipeEmptiesTheCardsAndTheText() async throws {
        let rig = try await makeStoreRig()
        try await project(rig, [try PerriAnswerFixture.cardObject()])
        rig.store.perriAnswerStore.openReview(host: "mac-b", decisionId: id)
        try await send(rig, try PerriAnswerFixture.textFrame())
        XCTAssertEqual(rig.store.perriAnswerStore.review?.state, try shown())

        rig.store.wipeAll()

        XCTAssertNil(rig.store.perriAnswerStore.review)
        XCTAssertTrue(rig.store.perriAnswerStore.attempts.isEmpty)
        XCTAssertTrue(storeCards(rig).isEmpty)
        XCTAssertTrue(rig.store.perriDecisionRows(primaryName: "studio").isEmpty)
        try await send(rig, try PerriAnswerFixture.textFrame())
        XCTAssertNil(rig.store.perriAnswerStore.review)
    }

    // MARK: - Privacy

    func testTheReviewTextNeverReachesDiskOrPreferences() async throws {
        let marker = "SECRET-REVIEW-TEXT-4419"
        XCTAssertFalse(ContentCache.cachedTypes.contains("perri_review_text"))
        let directory = try actTemporaryDirectory(for: self)
        let cache = ContentCache(url: directory.appendingPathComponent("content-cache.json"), debounce: 60)
        let rig = try await makeStoreRig(cache: cache)
        try await project(rig, [try PerriAnswerFixture.cardObject()])
        let answers = rig.store.perriAnswerStore
        answers.openReview(host: "mac-b", decisionId: id)
        try await send(rig, try editedReview {
            $0["body"] = "\(marker) body"
            $0["comments"] = [["path": "app/\(marker).rs", "line": 1, "side": "right", "body": "\(marker) c"]]
        })
        guard case .shown(let rendering)? = answers.review?.state else { return XCTFail("the text is not shown") }
        XCTAssertTrue(rendering.shownLines.joined().contains(marker), "the barrier: it did arrive")

        answers.reviewEndMoved(visible: true)
        answers.closeReview()
        cache.flush()

        XCTAssertNil(answers.review)
        let enumerator = try XCTUnwrap(FileManager.default.enumerator(at: directory, includingPropertiesForKeys: nil))
        let files = enumerator.allObjects.compactMap { $0 as? URL }
        XCTAssertFalse(files.isEmpty, "the cache was written (the hosts frame)")
        for file in files {
            guard let bytes = try? Data(contentsOf: file) else { continue }
            XCTAssertNil(bytes.range(of: Data(marker.utf8)), file.lastPathComponent)
        }
        let preferences = rig.defaults.persistentDomain(forName: rig.suite) ?? [:]
        XCTAssertFalse(String(describing: preferences).contains(marker))
        for value in preferences.values.compactMap({ $0 as? Data }) {
            XCTAssertNil(value.range(of: Data(marker.utf8)))
        }
    }
}
