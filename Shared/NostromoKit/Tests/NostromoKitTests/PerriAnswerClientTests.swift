// NostromoKit — PerriAnswerClientTests.swift
//
// Answering one of Perri's decisions from this device, with the real Act stack and the fakes at the edges
// (software key, fake authenticator, fake transport, hand-moved clocks). An answer posts a GitHub review
// under the operator's name, so what these guard is:
//   * every posting answer runs one fresh Face ID, even in an open Act session; Leave asks only when
//     no session is open; a cancel sends nothing and restores what was there;
//   * Approve against a request-changes recommendation is confirmed before anything is asked;
//   * what is signed is what the phone computed from what it drew, and the card is checked again after
//     Face ID;
//   * a signed answer goes within 60 s or never, byte for byte; NOTHING is transmitted after 60 s;
//   * every result and refusal ends in the right state.
//
// Nothing here uses the wall clock: the rig's clocks move by hand.
//
// `PerriAnswerFixture` and `PerriAnswerSetup` are shared with the other Perri answer test files.

import XCTest
import CryptoKit
import LocalAuthentication
@testable import NostromoKit

// MARK: - Fixtures (tests/fixtures/act)

enum PerriAnswerFixture {
    static let host = "mac-b"
    static let device = "Ada's iPhone"
    /// The id of the golden's first card.
    static let decisionId = "AbCdEfGhIjKlMnOpQrStUv"
    static let nonce = "n0Nc3-n0Nc3_n0Nc3-n0Nc"
    static let otherNonce = "m1Od4-m1Od4_m1Od4-m1Od"
    static let now = Date(timeIntervalSince1970: 1_795_000_100)

    static func data(_ name: String, from filePath: String = #filePath) throws -> Data {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent("tests/fixtures/act/\(name)")
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw ActFixtureError.missing
        }
        return try Data(contentsOf: url)
    }

    static func object(_ name: String) throws -> [String: Any] { try actJSONObject(try data(name)) }

    /// One card of the golden projection (0: request changes, 1: protected, 2: batch, 3: posted), edited,
    /// with `card_digest` recomputed so it is what an honest Mac would send for it.
    static func cardObject(_ index: Int = 0, _ edit: (inout [String: Any]) -> Void = { _ in }) throws
        -> [String: Any] {
        let state = try object("server-perri-device-state.json")
        let decisions = try XCTUnwrap(state["decisions"] as? [[String: Any]])
        var card = decisions[index]
        edit(&card)
        card["card_digest"] = PerriDecisionDigest.digest(of: PerriDecisionDigest.cardBytes(try decode(card)))
        return card
    }

    static func decode(_ object: [String: Any]) throws -> PerriDeviceDecisionCard {
        try JSONDecoder().decode(PerriDeviceDecisionCard.self,
                                 from: JSONSerialization.data(withJSONObject: object))
    }

    static func card(_ index: Int = 0, _ edit: (inout [String: Any]) -> Void = { _ in }) throws
        -> PerriDeviceDecisionCard {
        try decode(try cardObject(index, edit))
    }

    static func review(event: String?, hasText: Bool, comments: Int, withheld: String? = nil) -> [String: Any] {
        var review: [String: Any] = ["has_text": hasText, "comment_count": comments]
        review["event"] = NSNull()
        review["text_withheld"] = NSNull()
        if let event { review["event"] = event }
        if let withheld { review["text_withheld"] = withheld }
        return review
    }

    /// Recommends Approve with no drafted text: Approve posts a bare approval, nothing to read.
    static func plainApprove(_ edit: inout [String: Any]) {
        edit["recommendation"] = "approve"
        edit["answers"] = ["approve", "leave"]
        edit["review"] = review(event: nil, hasText: false, comments: 0)
    }

    /// Recommends Approve WITH drafted text: it has to be read first.
    static func approveWithText(_ edit: inout [String: Any]) {
        edit["recommendation"] = "approve"
        edit["answers"] = ["approve", "leave"]
        edit["review"] = review(event: "approve", hasText: true, comments: 2)
    }

    /// The golden review text frame as a JSON object.
    static func textFrame() throws -> [String: Any] { try object("server-perri-review-text.json") }

    static func text() throws -> PerriDeviceReviewText {
        let review = try XCTUnwrap(try textFrame()["review"] as? [String: Any])
        return try JSONDecoder().decode(PerriDeviceReviewText.self,
                                        from: JSONSerialization.data(withJSONObject: review))
    }

    static func reviewDigest(_ review: PerriDeviceReviewText?) -> String {
        PerriDecisionDigest.digest(of: PerriDecisionDigest.reviewBytes(review))
    }

    static func hosted(_ object: [String: Any]) throws -> HostedServerMsg {
        ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: object))
    }

    static func input(_ card: PerriDeviceDecisionCard, host: String = PerriAnswerFixture.host,
                      attempt: PerriAnswerAttempt? = nil) -> PerriDecisionCardInput {
        PerriDecisionCardInput(host: host, card: card, device: device, attempt: attempt, now: now)
    }
}

// MARK: - The setup

/// What `DaemonStore` wires for answering, over an `ActRig`. `inputs` stands for the Mac's projection.
@MainActor
final class PerriAnswerSetup {
    final class Inputs { var byHost: [String: [PerriDecisionCardInput]] = [:] }

    let rig: ActRig
    let answers: PerriAnswerStore
    let inputs: Inputs

    init(connected: Bool = true) async {
        let rig = ActRig(connected: connected)
        rig.transport.primaryHostName = "studio"
        rig.putAtAct(hostsAccepted: [PerriAnswerFixture.host, "air"])
        let answers = PerriAnswerStore(transport: rig.transport, client: rig.client, store: rig.store,
                                       session: rig.session, clock: rig.clock)
        let inputs = Inputs()
        answers.inputsSource = { [inputs] host in inputs.byHost[host] ?? [] }
        await actPump()
        self.rig = rig
        self.answers = answers
        self.inputs = inputs
    }

    /// Replaces (or adds) the card with this id on its host.
    func put(_ card: PerriDeviceDecisionCard, edit: (inout PerriDecisionCardInput) -> Void = { _ in }) {
        var input = PerriAnswerFixture.input(card)
        edit(&input)
        var list = inputs.byHost[PerriAnswerFixture.host] ?? []
        if let at = list.firstIndex(where: { $0.card.id == card.id }) { list[at] = input } else { list.append(input) }
        inputs.byHost[PerriAnswerFixture.host] = list
    }

    func remove(_ id: String) {
        inputs.byHost[PerriAnswerFixture.host]?.removeAll { $0.card.id == id }
    }

    /// The card as a view holds it now: the store's reading and attempt filled in.
    func model(_ id: String = PerriAnswerFixture.decisionId,
               file: StaticString = #filePath, line: UInt = #line) throws -> PerriDecisionCardModel {
        let input = try XCTUnwrap(inputs.byHost[PerriAnswerFixture.host]?.first { $0.card.id == id },
                                  file: file, line: line)
        return answers.card(input)
    }

    func attempt(_ id: String = PerriAnswerFixture.decisionId) -> PerriAnswerAttempt? {
        answers.attempts["\(PerriAnswerFixture.host)|\(id)"]
    }

    func phase(_ id: String = PerriAnswerFixture.decisionId) -> PerriAnswerAttempt.Phase? { attempt(id)?.phase }

    var frames: [[String: Any]] { rig.transport.sends("device_act_perri_decide") }
    var frameData: [Data] { rig.transport.sendData("device_act_perri_decide") }
    var statusReads: [[String: Any]] { rig.transport.sends("device_act_status") }
    var reads: [[String: Any]] { rig.transport.sends("perri_review_read") }

    func deliver(_ frame: HostedServerMsg) async {
        rig.transport.frames.send(frame)
        await actPump()
    }

    func deliver(_ object: [String: Any]) async throws {
        await deliver(try PerriAnswerFixture.hosted(object))
    }

    func result(_ id: String, _ state: ActResultState, reason: ActRefusalReason? = nil,
                by: String? = nil, choice: String? = nil) async {
        await deliver(actResultFrame(id, state, host: PerriAnswerFixture.host, reason: reason, by: by,
                                     choice: choice))
    }

    /// Lets time pass and the store notice.
    func pass(milliseconds: Int) {
        rig.time.advance(milliseconds: milliseconds)
        answers.checkTimeouts()
    }

    func pass(seconds: Int) { pass(milliseconds: seconds * 1000) }

    /// Opens the sheet and delivers the golden text (or `frame`) for it.
    func openWithText(_ id: String = PerriAnswerFixture.decisionId, _ frame: [String: Any]? = nil) async throws {
        answers.openReview(host: PerriAnswerFixture.host, decisionId: id)
        var object = try frame ?? PerriAnswerFixture.textFrame()
        object["decision_id"] = id
        try await deliver(object)
    }

    /// Reads the open review to its end (a full second there), leaving the sheet open.
    func readToEnd() {
        answers.reviewGeometryReported()
        answers.reviewEndMoved(visible: true)
        pass(seconds: 1)
    }

    func read(_ id: String = PerriAnswerFixture.decisionId) async throws {
        try await openWithText(id)
        readToEnd()
        answers.closeReview()
    }

    /// Answers and waits until it is on the wire; returns the action id.
    @discardableResult
    func send(_ answer: PerriDecideAnswer, _ id: String = PerriAnswerFixture.decisionId, confirmed: Bool = false,
              file: StaticString = #filePath, line: UInt = #line) async throws -> String {
        let before = frames.count
        let card = try model(id)
        XCTAssertEqual(answers.answer(answer, on: card, confirmed: confirmed), .started, file: file, line: line)
        await actEventually("the answer is sent", file: file, line: line) { self.frames.count == before + 1 }
        let proof = try XCTUnwrap(frames.last?["proof"] as? [String: Any], file: file, line: line)
        return try XCTUnwrap(proof["action_id"] as? String, file: file, line: line)
    }

    /// Taps an answer and leaves its Face ID prompt up.
    func holdAtFaceID(_ answer: PerriDecideAnswer, file: StaticString = #filePath, line: UInt = #line) async throws {
        rig.authenticator.mode = .suspend
        let card = try model()
        XCTAssertEqual(answers.answer(answer, on: card), .started, file: file, line: line)
        await actEventually("Face ID is up", file: file, line: line) { self.rig.authenticator.pendingCount == 1 }
    }

    func passFaceID() {
        rig.authenticator.resumePending(with: SpyContext())
        rig.authenticator.mode = .succeed
    }
}

// MARK: - Tests

@MainActor
final class PerriAnswerClientTests: XCTestCase {

    private typealias Phase = PerriAnswerAttempt.Phase

    private var id: String { PerriAnswerFixture.decisionId }

    /// A setup with one plain-Approve card (nothing to read).
    private func plain() async throws -> PerriAnswerSetup {
        let setup = await PerriAnswerSetup()
        setup.put(try PerriAnswerFixture.card(0, PerriAnswerFixture.plainApprove))
        return setup
    }

    /// A setup with the golden request-changes card.
    private func changes() async throws -> PerriAnswerSetup {
        let setup = await PerriAnswerSetup()
        setup.put(try PerriAnswerFixture.card())
        return setup
    }

    private func assertNothingHappened(_ setup: PerriAnswerSetup, _ message: String,
                                       file: StaticString = #filePath, line: UInt = #line) async {
        await actSettle()
        XCTAssertEqual(setup.rig.authenticator.callCount, 0, "\(message): no Face ID", file: file, line: line)
        XCTAssertTrue(setup.frames.isEmpty, "\(message): nothing sent", file: file, line: line)
        XCTAssertTrue(setup.answers.attempts.isEmpty, "\(message): no attempt", file: file, line: line)
    }

    // MARK: Face ID

    func testAPostingAnswerAsksForItsOwnFaceIDEvenInAnOpenActSessionAndSpendsItOnce() async throws {
        let setup = try await plain()
        await setup.rig.unlock()
        let reason = try setup.model().promptReason(for: .approve)

        try await setup.send(.approve)

        XCTAssertEqual(setup.rig.authenticator.callCount, 2, "the session's own, then the answer's")
        XCTAssertEqual(setup.rig.authenticator.reasons.last, reason)
        XCTAssertTrue(reason.hasPrefix("Approve "), reason)
        XCTAssertTrue(reason.hasSuffix("#6463 on GitHub"), reason)
        let contexts = setup.rig.authenticator.contexts
        XCTAssertGreaterThanOrEqual(contexts[1].invalidateCount, 1, "one signature, then gone")
        XCTAssertEqual(contexts[0].invalidateCount, 0, "the Act session is left as it was")
        XCTAssertTrue(setup.rig.session.isUnlocked)
    }

    func testEveryPostingAnswerAsksAgain() async throws {
        let setup = await PerriAnswerSetup()
        setup.put(try PerriAnswerFixture.card(2) { $0["id"] = "batch-1" })
        setup.put(try PerriAnswerFixture.card(2) { $0["id"] = "batch-2" })

        try await setup.send(.approve, "batch-1")
        try await setup.send(.approve, "batch-2")

        XCTAssertEqual(setup.rig.authenticator.reasons, ["Approve 3 PRs on GitHub", "Approve 3 PRs on GitHub"])
        XCTAssertTrue(setup.rig.authenticator.contexts.allSatisfy { $0.invalidateCount >= 1 })
    }

    func testRequestChangesAsksForFaceIDSayingSo() async throws {
        let setup = try await changes()
        try await setup.read()
        await setup.rig.unlock()
        let reason = try setup.model().promptReason(for: .requestChanges)

        try await setup.send(.requestChanges)

        XCTAssertEqual(setup.rig.authenticator.callCount, 2)
        XCTAssertEqual(setup.rig.authenticator.reasons.last, reason)
        XCTAssertTrue(reason.hasPrefix("Request changes on "), reason)
        XCTAssertTrue(reason.hasSuffix("#6463"), reason)
    }

    func testLeaveInAnOpenActSessionAsksForNothing() async throws {
        let setup = try await changes()
        await setup.rig.unlock()

        try await setup.send(.leave)

        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "only the one that opened the session")
    }

    func testLeaveWithNoSessionAsksOnceSayingWhatItIsFor() async throws {
        let setup = await PerriAnswerSetup()
        setup.put(try PerriAnswerFixture.card(2))

        try await setup.send(.leave)

        XCTAssertEqual(setup.rig.authenticator.reasons, ["Leave 3 PRs for mac-b"])
    }

    func testCancellingFaceIDSendsNothingAndLeavesNoAttempt() async throws {
        for answer in [PerriDecideAnswer.approve, .leave] {
            let setup = try await plain()
            setup.rig.authenticator.mode = .fail
            let card = try setup.model()

            XCTAssertEqual(setup.answers.answer(answer, on: card), .started)
            await actEventually("Face ID was asked") { setup.rig.authenticator.callCount == 1 }
            await actEventually("the attempt is gone") { setup.attempt() == nil }
            await actSettle()

            XCTAssertTrue(setup.frames.isEmpty, "\(answer)")
        }
    }

    func testCancellingFaceIDPutsTheEarlierAttemptBackExactly() async throws {
        for answer in [PerriDecideAnswer.approve, .leave] {
            let setup = try await plain()
            let first = try await setup.send(.approve)
            await setup.result(first, .refused, reason: .rateLimited)
            let earlier = try XCTUnwrap(setup.attempt())
            XCTAssertEqual(earlier.phase, .refused(.rateLimited))
            setup.rig.session.lock()
            setup.rig.authenticator.mode = .fail
            let card = try setup.model()

            XCTAssertEqual(setup.answers.answer(answer, on: card), .started)
            await actEventually("Face ID was asked again") { setup.rig.authenticator.callCount == 2 }
            await actEventually("the earlier attempt is back") { setup.attempt() == earlier }
            await actSettle()

            XCTAssertEqual(setup.frames.count, 1, "\(answer)")
        }
    }

    func testAPromptAnsweredAfterTheAppWentToTheBackgroundSendsNothing() async throws {
        let setup = try await plain()
        try await setup.holdAtFaceID(.approve)

        setup.rig.session.scenePhaseChanged(to: .background)
        setup.passFaceID()

        await actEventually("the attempt is gone") { setup.attempt() == nil }
        await actSettle()
        XCTAssertTrue(setup.frames.isEmpty)
    }

    func testAnAnswerWaitsForTheAppToBeActiveAgainAfterTheFaceIDSheet() async throws {
        let setup = try await plain()
        try await setup.holdAtFaceID(.approve)

        setup.rig.session.scenePhaseChanged(to: .inactive)
        setup.passFaceID()
        await actSettle()
        XCTAssertTrue(setup.frames.isEmpty, "nothing goes while the app is not active")

        setup.rig.session.scenePhaseChanged(to: .active)

        await actEventually("the answer is sent") { setup.frames.count == 1 }
    }

    // MARK: Confirmation

    func testApproveAgainstARequestChangesRecommendationIsConfirmedBeforeFaceID() async throws {
        let setup = try await changes()
        XCTAssertEqual(setup.answers.answer(.approve, on: try setup.model()), .unavailable,
                       "not before her review is read")
        try await setup.read()
        let card = try setup.model()

        XCTAssertEqual(setup.answers.answer(.approve, on: card), .needsConfirmation)
        await assertNothingHappened(setup, "unconfirmed")

        try await setup.send(.approve, confirmed: true)

        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
        XCTAssertEqual(setup.frames.first?["answer"] as? String, "approve")
        XCTAssertEqual(setup.frames.first?["review_digest"] as? String,
                       PerriAnswerFixture.reviewDigest(PerriDecisionDigest.bareApproval), "without her comments")
    }

    func testNoOtherAnswerNeedsConfirmation() async throws {
        let approving = try await plain()
        let approveCard = try approving.model()
        XCTAssertEqual(approving.answers.answer(.approve, on: approveCard), .started)

        let requesting = try await changes()
        try await requesting.read()
        let requestCard = try requesting.model()
        XCTAssertEqual(requesting.answers.answer(.requestChanges, on: requestCard), .started)

        let leaving = try await changes()
        let leaveCard = try leaving.model()
        XCTAssertEqual(leaving.answers.answer(.leave, on: leaveCard), .started)
    }

    // MARK: Unavailable

    func testAnAnswerThatIsNotEnabledDoesNothingAtAll() async throws {
        let cases: [(String, (inout PerriDecisionCardInput) -> Void)] = [
            ("no Act", { $0.holdsAct = false }),
            ("not accepted", { $0.isAccepted = false }),
            ("Perri from devices off", { $0.gate = .switchedOff }),
            ("an unknown gate", { $0.gate = .unknown }),
            ("the Mac away", { $0.isAway = true }),
            ("no link", { $0.canSend = false }),
        ]
        for (name, edit) in cases {
            let setup = await PerriAnswerSetup()
            setup.put(try PerriAnswerFixture.card(0, PerriAnswerFixture.plainApprove), edit: edit)
            let card = try setup.model()

            for answer in [PerriDecideAnswer.approve, .leave] {
                XCTAssertEqual(setup.answers.answer(answer, on: card), .unavailable, name)
            }
            await assertNothingHappened(setup, name)
        }
    }

    func testAnEndedCardAnAnswerItDoesNotOfferAndACardThatFailsItsDigestAreUnavailable() async throws {
        let ended = await PerriAnswerSetup()
        ended.put(try PerriAnswerFixture.card { $0["state"] = "posted" })
        let endedCard = try ended.model()
        XCTAssertEqual(ended.answers.answer(.leave, on: endedCard), .unavailable)
        await assertNothingHappened(ended, "posted")

        let notOffered = try await plain()
        let notOfferedCard = try notOffered.model()
        XCTAssertEqual(notOffered.answers.answer(.requestChanges, on: notOfferedCard), .unavailable)
        await assertNothingHappened(notOffered, "not offered")

        // The Mac's digest is not what this card hashes to.
        let forged = await PerriAnswerSetup()
        var object = try PerriAnswerFixture.cardObject(0, PerriAnswerFixture.plainApprove)
        object["card_digest"] = String(repeating: "A", count: 43)
        forged.put(try PerriAnswerFixture.decode(object))
        let forgedCard = try forged.model()
        for answer in [PerriDecideAnswer.approve, .leave] {
            XCTAssertEqual(forged.answers.answer(answer, on: forgedCard), .unavailable)
        }
        await assertNothingHappened(forged, "forged digest")
    }

    func testRequestChangesIsUnavailableUntilTheTextWasRead() async throws {
        let setup = try await changes()
        let card = try setup.model()

        XCTAssertEqual(setup.answers.answer(.requestChanges, on: card), .unavailable)

        await assertNothingHappened(setup, "unread")
    }

    // MARK: What is sent

    func testTheFrameCarriesThePhonesOwnDigestsAndVerifiesUnderTheDevicesKey() async throws {
        let text = try PerriAnswerFixture.text()
        let cases: [(PerriDecideAnswer, Bool, String)] = [
            (.requestChanges, false, PerriAnswerFixture.reviewDigest(text)),
            (.approve, true, PerriAnswerFixture.reviewDigest(PerriDecisionDigest.bareApproval)),
            (.leave, false, PerriAnswerFixture.reviewDigest(nil)),
        ]
        for (answer, confirmed, reviewDigest) in cases {
            let setup = try await changes()
            try await setup.read()
            let card = try setup.model()

            let actionId = try await setup.send(answer, confirmed: confirmed)

            let frame = try XCTUnwrap(setup.frames.first)
            XCTAssertEqual(Set(frame.keys), ["type", "host", "decision_id", "card_digest", "review_digest", "nonce",
                                             "answer", "proof"], "\(answer)")
            XCTAssertEqual(frame["host"] as? String, "mac-b")
            XCTAssertEqual(frame["decision_id"] as? String, id)
            XCTAssertEqual(frame["card_digest"] as? String, card.localDigest)
            XCTAssertEqual(frame["review_digest"] as? String, reviewDigest, "\(answer)")
            XCTAssertEqual(frame["nonce"] as? String, PerriAnswerFixture.nonce)
            XCTAssertEqual(frame["answer"] as? String, answer.rawValue)
            let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
            XCTAssertTrue(actIsLowercaseUUIDv4(actionId))
            let createdAt = try XCTUnwrap((proof["created_at_ms"] as? NSNumber)?.uint64Value)
            let bytes = try ActProof.actionBytes(
                kind: .perriDecide, deviceId: setup.rig.credential.deviceId, host: "mac-b", tag: "perri",
                actionId: actionId, createdAtMs: createdAt,
                body: ActProof.perriDecideBody(decisionId: id, cardDigest: card.localDigest,
                                               reviewDigest: reviewDigest, answer: answer,
                                               nonce: PerriAnswerFixture.nonce))
            XCTAssertTrue(actVerifies(signature: try XCTUnwrap(proof["sig"] as? String), over: bytes,
                                      publicKeyX963: setup.rig.publicKeyX963), "\(answer)")
        }
    }

    func testAnApprovalWithDraftedTextSignsTheTextThatWasRead() async throws {
        let setup = await PerriAnswerSetup()
        setup.put(try PerriAnswerFixture.card(0, PerriAnswerFixture.approveWithText))
        var frame = try PerriAnswerFixture.textFrame()
        var review = try XCTUnwrap(frame["review"] as? [String: Any])
        review["event"] = "approve"
        frame["review"] = review
        try await setup.openWithText(id, frame)
        setup.readToEnd()
        let golden = try PerriAnswerFixture.text()
        let shown = PerriDeviceReviewText(event: .approve, body: golden.body, comments: golden.comments)

        try await setup.send(.approve)

        XCTAssertEqual(setup.frames.first?["review_digest"] as? String, PerriAnswerFixture.reviewDigest(shown))
    }

    func testTheAnswerIsSignedWithTheTimeAfterFaceID() async throws {
        let setup = try await plain()
        try await setup.holdAtFaceID(.approve)

        setup.rig.time.advance(seconds: 300)
        setup.rig.time.wallMs += 300_000
        let afterFaceID = setup.rig.clock.createdAtMs()
        setup.passFaceID()

        await actEventually("the answer is sent") { setup.frames.count == 1 }
        let proof = try XCTUnwrap(setup.frames.first?["proof"] as? [String: Any])
        XCTAssertEqual((proof["created_at_ms"] as? NSNumber)?.uint64Value, afterFaceID,
                       "a slow Face ID does not eat the minute")
    }

    // MARK: The check after Face ID

    private func afterFaceID(_ change: (PerriAnswerSetup) throws -> Void) async throws -> PerriAnswerSetup {
        let setup = try await plain()
        try await setup.holdAtFaceID(.approve)
        try change(setup)
        setup.passFaceID()
        await actEventually("the attempt is no longer being authenticated") { setup.phase() != .authenticating }
        await actSettle()
        XCTAssertTrue(setup.frames.isEmpty, "nothing signed, nothing sent")
        return setup
    }

    private func edited(_ edit: (inout [String: Any]) -> Void) throws -> PerriDeviceDecisionCard {
        try PerriAnswerFixture.card {
            PerriAnswerFixture.plainApprove(&$0)
            edit(&$0)
        }
    }

    func testACardThatIsGoneByTheTimeFaceIDPassesIsNotOpen() async throws {
        let setup = try await afterFaceID { $0.remove(PerriAnswerFixture.decisionId) }

        XCTAssertEqual(setup.phase(), .refused(.notOpen))
    }

    func testACardThatChangedDuringFaceIDMustBeLookedAtAgain() async throws {
        let changes: [(String, (inout [String: Any]) -> Void)] = [
            ("a new nonce", { $0["nonce"] = PerriAnswerFixture.otherNonce }),
            ("other reasoning", { $0["reasoning"] = "Something else entirely." }),
        ]
        for (name, edit) in changes {
            let card = try edited(edit)

            let setup = try await afterFaceID { $0.put(card) }

            XCTAssertEqual(setup.phase(), .refused(.decisionChanged), name)
        }
    }

    func testACardThatStoppedBeingOpenDuringFaceIDSaysWhy() async throws {
        let states: [(String, ActRefusalReason)] = [
            ("stale", .decisionStale), ("posting", .notOpen), ("posted", .notOpen), ("left", .notOpen),
            ("answered_on_github", .notOpen),
        ]
        for (state, reason) in states {
            let card = try edited { $0["state"] = state }

            let setup = try await afterFaceID { $0.put(card) }

            XCTAssertEqual(setup.phase(), .refused(reason), state)
        }
    }

    func testACardThatCanNoLongerBeAnsweredHereIsPutBack() async throws {
        let card = try edited { _ in }

        let setup = try await afterFaceID { $0.put(card) { $0.isAccepted = false } }

        XCTAssertNil(setup.attempt())
    }

    // MARK: One tap, one answer

    func testADoubleTapAsksOnceAndSendsOnce() async throws {
        let setup = try await plain()
        let stale = try setup.model()
        try await setup.holdAtFaceID(.approve)
        XCTAssertEqual(setup.phase(), .authenticating)

        _ = setup.answers.answer(.approve, on: stale)
        let current = try setup.model()
        XCTAssertEqual(setup.answers.answer(.approve, on: current), .unavailable)
        _ = setup.answers.answer(.leave, on: stale)
        setup.passFaceID()
        await actEventually("the answer is sent") { !setup.frames.isEmpty }
        _ = setup.answers.answer(.approve, on: stale)
        let sending = try setup.model()
        XCTAssertEqual(setup.answers.answer(.leave, on: sending), .unavailable, "while it is sending")
        await actSettle()

        XCTAssertEqual(setup.frames.count, 1)
        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
    }

    // MARK: No link, and the minute

    /// Signed while the link was down: waiting to go.
    private func signedOffline() async throws -> PerriAnswerSetup {
        let setup = try await plain()
        try await setup.holdAtFaceID(.approve)
        await setup.rig.setConnected(false)
        setup.passFaceID()
        await actEventually("it is signed and waiting") { setup.phase() == .sending }
        await actSettle()
        XCTAssertTrue(setup.frames.isEmpty)
        return setup
    }

    func testWithNoLinkTheSignedAnswerGoesOnReconnectInsideTheMinute() async throws {
        let setup = try await signedOffline()
        let signedAtMs = setup.rig.clock.createdAtMs()
        setup.pass(seconds: 59)
        XCTAssertEqual(setup.phase(), .sending)
        setup.rig.time.wallMs += 59_000

        await setup.rig.setConnected(true)

        await actEventually("the answer is sent") { setup.frames.count == 1 }
        let proof = try XCTUnwrap(setup.frames.first?["proof"] as? [String: Any])
        XCTAssertEqual((proof["created_at_ms"] as? NSNumber)?.uint64Value, signedAtMs, "what was signed then")
        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "no second Face ID")
    }

    func testAnAnswerNeverSentExpiresAtOneMinuteAndNeverGoes() async throws {
        let setup = try await signedOffline()

        setup.pass(seconds: 61)
        XCTAssertEqual(setup.phase(), .expired)

        await setup.rig.setConnected(true)
        setup.answers.didBecomeActive()
        setup.pass(seconds: 60)
        await actSettle()

        XCTAssertTrue(setup.frames.isEmpty)
        XCTAssertEqual(setup.phase(), .expired)
    }

    func testAReconnectOrAWakeAfterTheMinuteSendsNothingEvenBeforeTheTimerRan() async throws {
        let reconnected = try await signedOffline()
        reconnected.rig.time.advance(seconds: 61)
        await reconnected.rig.setConnected(true)
        await actSettle()
        XCTAssertTrue(reconnected.frames.isEmpty)
        reconnected.answers.checkTimeouts()
        XCTAssertEqual(reconnected.phase(), .expired)

        let woken = try await signedOffline()
        woken.rig.time.advance(seconds: 61)
        woken.answers.didBecomeActive()
        await woken.rig.setConnected(true)
        woken.answers.didBecomeActive()
        await actSettle()
        XCTAssertTrue(woken.frames.isEmpty)
    }

    func testASentAnswerWhoseLinkIsDownAtOneMinuteMayHaveReachedAndALaterResultStillCorrectsIt() async throws {
        let setup = try await plain()
        let actionId = try await setup.send(.approve)
        await setup.rig.setConnected(false)

        setup.pass(seconds: 61)
        XCTAssertEqual(setup.phase(), .refused(.mayHaveReached))
        await setup.rig.setConnected(true)
        await actSettle()
        XCTAssertEqual(setup.frames.count, 1, "nothing is transmitted after the minute")

        await setup.result(actionId, .answered, by: PerriAnswerFixture.device, choice: "approve")

        XCTAssertEqual(setup.phase(), .accepted)
    }

    func testAnExpiredAnswerThatTurnsOutTakenDuringTheNextFaceIDStopsTheSecondOne() async throws {
        let cases: [(ActResultState, String, Phase)] = [
            (.answered, "approve", .accepted),
            (.answeredElsewhere, "leave", .answeredElsewhere(by: "mac-b", answer: .leave)),
        ]
        for (state, choice, outcome) in cases {
            let setup = try await plain()
            let actionId = try await setup.send(.approve)
            let firstTap = try XCTUnwrap(setup.attempt()?.id)
            await setup.rig.setConnected(false)
            setup.pass(seconds: 61)
            XCTAssertEqual(setup.phase(), .refused(.mayHaveReached))
            await setup.rig.setConnected(true)
            await actSettle()
            try await setup.holdAtFaceID(.approve)

            await setup.result(actionId, state, choice: choice)
            setup.passFaceID()
            await actEventually("the second tap is over") { setup.phase() != .authenticating }
            await actSettle()

            XCTAssertEqual(setup.frames.count, 1, "\(state): nothing more is signed or sent")
            XCTAssertEqual(setup.phase(), outcome, "\(state)")
            XCTAssertEqual(setup.attempt()?.id, firstTap, "\(state): the first answer is the one shown")
        }
    }

    func testASentAnswerWithNoResultAtOneMinuteIsAskedAboutOnceThenMayHaveReached() async throws {
        let setup = try await plain()
        let actionId = try await setup.send(.approve)

        setup.pass(seconds: 59)
        XCTAssertTrue(setup.statusReads.isEmpty)
        setup.pass(seconds: 2)
        setup.answers.checkTimeouts()

        XCTAssertEqual(setup.statusReads.count, 1)
        XCTAssertEqual(setup.statusReads.first?["host"] as? String, "mac-b")
        XCTAssertEqual(setup.statusReads.first?["action_ids"] as? [String], [actionId])
        XCTAssertEqual(setup.phase(), .sending, "the read has time to be answered")

        setup.pass(seconds: 11)

        XCTAssertEqual(setup.phase(), .refused(.mayHaveReached))
        setup.pass(seconds: 60)
        await actSettle()
        XCTAssertEqual(setup.frames.count, 1)
        XCTAssertEqual(setup.statusReads.count, 1)
    }

    func testAnAnswerTheMacNeverReceivedGoesAgainByteForByteInsideTheMinute() async throws {
        let setup = try await plain()
        let actionId = try await setup.send(.approve)
        setup.pass(seconds: 30)

        await setup.result(actionId, .neverReceived)

        await actEventually("it goes again") { setup.frames.count == 2 }
        XCTAssertEqual(setup.frameData[1], setup.frameData[0])
        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
    }

    func testAnAnswerTheMacNeverReceivedAfterTheMinuteExpires() async throws {
        let setup = try await plain()
        let actionId = try await setup.send(.approve)
        setup.pass(seconds: 61)

        await setup.result(actionId, .neverReceived)
        await actSettle()

        XCTAssertEqual(setup.phase(), .expired)
        XCTAssertEqual(setup.frames.count, 1)
    }

    // MARK: Results

    private func goldenResult(_ name: String, answering actionId: String) throws -> [String: Any] {
        var object = try XCTUnwrap(
            try PerriAnswerFixture.object("server-device-act-result-perri.json")[name] as? [String: Any], name)
        object["action_id"] = actionId
        return object
    }

    func testAnAnsweredResultIsAccepted() async throws {
        let setup = try await changes()
        try await setup.read()
        let actionId = try await setup.send(.requestChanges)

        try await setup.deliver(try goldenResult("answered", answering: actionId))

        XCTAssertEqual(setup.phase(), .accepted)
        XCTAssertEqual(setup.attempt()?.answer, .requestChanges)
        XCTAssertEqual(setup.attempt()?.nonce, PerriAnswerFixture.nonce)
    }

    func testAnAnswerThatLostToAnotherSaysWhoAndWhat() async throws {
        let setup = try await plain()
        let actionId = try await setup.send(.approve)

        try await setup.deliver(try goldenResult("answered_elsewhere", answering: actionId))

        XCTAssertEqual(setup.phase(), .answeredElsewhere(by: "mac-b", answer: .approve))

        let unnamed = try await plain()
        let other = try await unnamed.send(.approve)
        await unnamed.result(other, .answeredElsewhere, choice: "leave")
        XCTAssertEqual(unnamed.phase(), .answeredElsewhere(by: "mac-b", answer: .leave), "the host, if unnamed")
    }

    func testARefusalKeepsItsReason() async throws {
        let golden: [(String, ActRefusalReason)] = [
            ("clock_skew", .clockSkew), ("decision_changed", .decisionChanged), ("decision_stale", .decisionStale),
            ("not_accepted", .notAccepted), ("not_answerable", .notAnswerable), ("not_open", .notOpen),
            ("perri_off", .perriOff), ("perri_unavailable", .perriUnavailable),
        ]
        for (name, reason) in golden {
            let setup = try await plain()
            let actionId = try await setup.send(.approve)
            try await setup.deliver(try goldenResult(name, answering: actionId))
            XCTAssertEqual(setup.phase(), .refused(reason), name)
        }
        for reason in [ActRefusalReason.hostUnreachable, .rateLimited, .expired, .badProof, .unknown] {
            let setup = try await plain()
            let actionId = try await setup.send(.approve)
            await setup.result(actionId, .refused, reason: reason)
            XCTAssertEqual(setup.phase(), .refused(reason), "a first copy: \(reason)")
        }
    }

    func testALostAnswerMayHaveReachedTheMac() async throws {
        let setup = try await plain()
        let actionId = try await setup.send(.approve)

        await setup.result(actionId, .lost)

        XCTAssertEqual(setup.phase(), .refused(.mayHaveReached))
    }

    func testWhatTurnsASecondCopyAwayDoesNotDenyTheFirst() async throws {
        for reason in [ActRefusalReason.hostUnreachable, .rateLimited] {
            let setup = try await plain()
            let actionId = try await setup.send(.approve)
            await setup.result(actionId, .neverReceived)
            await actEventually("it goes again") { setup.frames.count == 2 }

            await setup.result(actionId, .refused, reason: reason)

            XCTAssertEqual(setup.phase(), .refused(.mayHaveReached), "\(reason)")
        }
    }

    func testARefusedAnswerCanBeGivenAgainWithANewFaceIDAndSignature() async throws {
        let setup = try await plain()
        let first = try await setup.send(.approve)
        await setup.result(first, .refused, reason: .rateLimited)

        let second = try await setup.send(.approve)

        XCTAssertNotEqual(second, first)
        XCTAssertEqual(setup.rig.authenticator.callCount, 2)
    }

    func testAnAcknowledgementOrAnotherActionsResultKeepsItSending() async throws {
        let setup = try await plain()
        let actionId = try await setup.send(.approve)

        await setup.result(actionId, .received)
        await setup.result(actionId, .unrecognized)
        await setup.result("someone-elses-action", .refused, reason: .rateLimited)
        await actSettle()

        XCTAssertEqual(setup.phase(), .sending)
        await setup.result(actionId, .answered)
        XCTAssertEqual(setup.phase(), .accepted)
    }

    func testADecisionChangedRefusalForgetsTheReadingSoTheTextMustBeReadAgain() async throws {
        let setup = try await changes()
        try await setup.read()
        XCTAssertEqual(try setup.model().input.reading?.isRead, true)
        let actionId = try await setup.send(.requestChanges)

        await setup.result(actionId, .refused, reason: .decisionChanged)

        XCTAssertNil(try setup.model().input.reading)
        XCTAssertFalse(try setup.model().enabledAnswers.contains(.requestChanges))
    }

    // MARK: Projections, wipe and late frames

    func testAnAttemptWhoseDecisionTheMacNoLongerListsIsForgotten() async throws {
        let setup = try await plain()
        let actionId = try await setup.send(.approve)
        setup.answers.noteProjection(host: "mac-b")
        XCTAssertNotNil(setup.attempt(), "still listed")

        setup.remove(id)
        setup.answers.noteProjection(host: "mac-b")

        XCTAssertNil(setup.attempt())
        await setup.result(actionId, .answered)
        XCTAssertNil(setup.attempt(), "and a late result does not bring it back")
    }

    func testAWipeForgetsAttemptsAndSendsInFlightAndALateResultRestoresNothing() async throws {
        let sent = try await plain()
        let actionId = try await sent.send(.approve)
        sent.answers.wipe()
        await sent.result(actionId, .refused, reason: .rateLimited)
        await actSettle()
        XCTAssertTrue(sent.answers.attempts.isEmpty)

        let waiting = try await signedOffline()
        waiting.answers.wipe()
        await waiting.rig.setConnected(true)
        waiting.answers.didBecomeActive()
        await actSettle()
        XCTAssertTrue(waiting.frames.isEmpty)
        XCTAssertTrue(waiting.answers.attempts.isEmpty)
    }

    func testAWipeWhileFaceIDIsUpSendsNothing() async throws {
        let setup = try await plain()
        try await setup.holdAtFaceID(.approve)

        setup.answers.wipe()
        setup.passFaceID()
        await actSettle()

        XCTAssertTrue(setup.frames.isEmpty)
        XCTAssertTrue(setup.answers.attempts.isEmpty)
    }
}
