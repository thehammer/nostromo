// NostromoKit — DenyAllModelTests.swift
//
// The state behind the Deny-only confirm an approval notification's "Deny" action opens (N1), over a fake
// backend (it records `denyAll` calls and lets the test drive each card's progress) and a recording poster.
//
//   - Nothing is signed until the operator presses the one button: attaching, being offered cards and a failed
//     route never call the backend's `denyAll`; pressing it before the cards are on screen does nothing;
//   - the button denies exactly the cards that were offered;
//   - all denied: "Denied from <device>", and the delivered notification is REPLACED by those words;
//   - Face ID cancelled: back to the cards, nothing posted;
//   - answered by someone else first: who, and nothing posted (nothing went wrong);
//   - anything that stops a deny says so on screen and in exactly ONE local notification, never again;
//   - "nothing was sent" is said only when nothing was transmitted: a deny that may have reached the Mac says so;
//   - the body of every notice is one of a fixed set of phrases: no word of a request ever reaches one;
//   - a deny that never gets a result stops waiting at the signed answer's own expiry (injected sleeper).

import XCTest
import Combine
@testable import NostromoKit

@MainActor
private final class FakeDenyBackend: DenyAllBackend {
    let progress = CurrentValueSubject<[String: ApprovalChoiceState], Never>([:])
    var approvalProgressPublisher: AnyPublisher<[String: ApprovalChoiceState], Never> {
        progress.eraseToAnyPublisher()
    }

    /// What `denyAll` answers.
    var response: HostedChatActions.ApprovalStart = .started
    /// The card ids of each `denyAll` call, in order.
    private(set) var denyAllCalls: [[String]] = []

    func denyAll(cards: [ApprovalCardModel]) -> HostedChatActions.ApprovalStart {
        denyAllCalls.append(cards.map { $0.card.cardId })
        return response
    }
}

@MainActor
private final class RecordingPoster: DenyNoticePoster {
    private(set) var posted: [DenyNotice] = []
    private(set) var replacedItems: [String] = []
    private(set) var replacements: [DenyNotice] = []

    func post(_ notice: DenyNotice) { posted.append(notice) }

    func replaceDelivered(item: String, with notice: DenyNotice) {
        replacedItems.append(item)
        replacements.append(notice)
    }

    var noticeCount: Int { posted.count + replacements.count }
}

/// A clock the test drives: every `sleep` suspends until `fire()` (or never, for one that is not fired).
@MainActor
private final class ManualSleeper {
    private var waiting: [(seconds: TimeInterval, continuation: CheckedContinuation<Void, Never>)] = []
    var requested: [TimeInterval] { waiting.map(\.seconds) }

    func sleep(_ seconds: TimeInterval) async {
        await withCheckedContinuation { waiting.append((seconds, $0)) }
    }

    /// Lets every pending sleep with `seconds` return.
    func fire(_ seconds: TimeInterval) {
        let due = waiting.filter { $0.seconds == seconds }
        waiting.removeAll { $0.seconds == seconds }
        for entry in due { entry.continuation.resume() }
    }
}

private final class ConnectionFlag {
    var connected: Bool
    init(_ connected: Bool) { self.connected = connected }
}

@MainActor
final class DenyAllModelTests: XCTestCase {

    private let host = "kobe"
    private let device = "Ada's iPhone"

    private struct Rig {
        let model: DenyAllModel
        let backend: FakeDenyBackend
        let poster: RecordingPoster
        let link: ConnectionFlag
    }

    private func makeRig(waitTimeout: TimeInterval = 30, connected: Bool = true,
                         sleeper: ManualSleeper? = nil, answerBound: TimeInterval = 65) -> Rig {
        let backend = FakeDenyBackend()
        let poster = RecordingPoster()
        let link = ConnectionFlag(connected)
        let payload = PushPayload(item: "approval-item-1", kind: .approval, host: host)
        let model = DenyAllModel(payload: payload, deviceName: device, poster: poster,
                                 isConnected: { link.connected }, waitTimeout: waitTimeout, answerBound: answerBound,
                                 sleep: { seconds in
                                     if let sleeper { await sleeper.sleep(seconds) }
                                     else { try? await Task.sleep(nanoseconds: UInt64(seconds * 1_000_000_000)) }
                                 })
        return Rig(model: model, backend: backend, poster: poster, link: link)
    }

    private func card(_ id: String) throws -> ApprovalCardModel {
        var object = try ApprovalCardFixtures.card("plain-bash")
        object["card_id"] = id
        object["stall_id"] = "stall-\(id)"
        return try ApprovalCardFixtures.model(try ApprovalCardFixtures.consistent(object))
    }

    /// Attached, offered `ids`, so the button is live.
    private func makeReadyRig(ids: [String] = ["card-1", "card-2"]) throws -> Rig {
        let rig = makeRig()
        rig.model.use(backend: rig.backend)
        rig.model.offer(cards: try ids.map { try card($0) })
        XCTAssertEqual(rig.model.phase, .ready)
        return rig
    }

    /// Presses the button and has every card of the batch report `state`.
    private func confirmAndSettle(_ rig: Rig, each state: ApprovalChoiceState, ids: [String] = ["card-1", "card-2"]) {
        rig.model.confirm()
        rig.backend.progress.send(Dictionary(uniqueKeysWithValues: ids.map { ($0, ApprovalChoiceState.authenticating) }))
        rig.backend.progress.send(Dictionary(uniqueKeysWithValues: ids.map { ($0, state) }))
    }

    // MARK: - Nothing is signed before the button

    func testAttachingOfferingCardsAndRoutingNeverCallDenyAll() throws {
        let rig = makeRig()
        rig.model.use(backend: rig.backend)
        XCTAssertTrue(rig.backend.denyAllCalls.isEmpty, "attached")

        rig.model.offer(cards: [try card("card-1")])
        rig.model.offer(cards: [try card("card-1"), try card("card-2")])
        XCTAssertEqual(rig.model.phase, .ready)
        XCTAssertTrue(rig.backend.denyAllCalls.isEmpty, "cards offered")

        rig.backend.progress.send(["card-1": .authenticating])
        rig.backend.progress.send(["card-1": .answered(.deny)])
        XCTAssertTrue(rig.backend.denyAllCalls.isEmpty, "progress of someone else's answer")

        rig.model.offer(cards: [])
        XCTAssertEqual(rig.model.phase, .finished)
        XCTAssertTrue(rig.backend.denyAllCalls.isEmpty, "the cards went away")
    }

    func testARouteThatFailedNeverCallsDenyAll() {
        for failure in [DenyAllModel.Failure.unresolved, .unreachable, .nothingWaiting] {
            let rig = makeRig()
            rig.model.refuse(failure)
            XCTAssertEqual(rig.model.phase, .finished)
            rig.model.confirm()
            XCTAssertTrue(rig.backend.denyAllCalls.isEmpty, "\(failure)")
        }
        let ended = makeRig()
        ended.model.refuse(ended: PushEndedWire(how: .timedOut, at: Date()))
        ended.model.confirm()
        XCTAssertTrue(ended.backend.denyAllCalls.isEmpty, "an item that ended")
    }

    func testPressingTheButtonBeforeTheCardsAreOnScreenDoesNothing() throws {
        let rig = makeRig()
        rig.model.confirm()                       // nothing attached yet
        XCTAssertEqual(rig.model.phase, .looking)

        rig.model.use(backend: rig.backend)
        rig.model.confirm()                       // attached, no cards yet
        XCTAssertEqual(rig.model.phase, .looking)
        XCTAssertTrue(rig.backend.denyAllCalls.isEmpty)
        XCTAssertEqual(rig.poster.noticeCount, 0)
    }

    // MARK: - The button

    func testTheButtonDeniesExactlyTheCardsThatWereOfferedAndOnlyOnce() throws {
        let rig = try makeReadyRig(ids: ["card-1", "card-2"])

        rig.model.confirm()
        rig.model.confirm()   // a second press while the first is under way

        XCTAssertEqual(rig.backend.denyAllCalls, [["card-1", "card-2"]])
        XCTAssertEqual(rig.model.phase, .denying)
    }

    func testTheButtonDeniesTheLatestOfferedCardsNotTheFirst() throws {
        let rig = try makeReadyRig(ids: ["card-1"])
        rig.model.offer(cards: [try card("card-1"), try card("card-2"), try card("card-3")])

        rig.model.confirm()

        XCTAssertEqual(rig.backend.denyAllCalls, [["card-1", "card-2", "card-3"]])
    }

    func testCardsOfferedWhileTheDeniesAreUnderWayDoNotJoinTheBatch() throws {
        let rig = try makeReadyRig(ids: ["card-1", "card-2"])
        rig.model.confirm()

        rig.model.offer(cards: [try card("card-1"), try card("card-2"), try card("card-3")])
        XCTAssertEqual(rig.backend.denyAllCalls, [["card-1", "card-2"]])
        XCTAssertEqual(rig.model.phase, .denying)
    }

    func testABusyBackendLeavesTheScreenReadyAndPostsNothing() throws {
        let rig = try makeReadyRig()
        rig.backend.response = .busy

        rig.model.confirm()

        XCTAssertEqual(rig.model.phase, .ready)
        XCTAssertEqual(rig.poster.noticeCount, 0)
    }

    func testABackendThatCannotSendFinishesWithOneCannotSendNotice() throws {
        let rig = try makeReadyRig()
        rig.backend.response = .unavailable

        rig.model.confirm()

        XCTAssertEqual(rig.model.phase, .finished)
        XCTAssertEqual(rig.model.statusLine, "Not denied: this device cannot answer for kobe right now")
        XCTAssertEqual(rig.poster.posted.count, 1)
        XCTAssertEqual(rig.poster.posted.first?.title, "Not denied: this device cannot answer for kobe right now")
        XCTAssertTrue(rig.poster.replacements.isEmpty)
    }

    // MARK: - Denied

    func testWhenEveryCardIsDeniedTheScreenSaysSoAndTheOriginalNotificationIsReplaced() throws {
        let rig = try makeReadyRig()

        confirmAndSettle(rig, each: .answered(.deny))

        XCTAssertEqual(rig.model.phase, .finished)
        XCTAssertEqual(rig.model.statusLine, "Denied from Ada's iPhone")
        XCTAssertEqual(rig.poster.replacedItems, ["approval-item-1"], "the notification of THIS item is replaced")
        XCTAssertEqual(rig.poster.replacements.count, 1)
        XCTAssertEqual(rig.poster.replacements.first?.title, "Denied from Ada's iPhone")
        XCTAssertTrue(rig.poster.posted.isEmpty, "a success is a replacement, not a second notification")
        XCTAssertEqual(rig.model.resultLine(forCard: "card-1"), "Denied from Ada's iPhone")
        XCTAssertEqual(rig.model.resultLine(forCard: "card-2"), "Denied from Ada's iPhone")
    }

    func testTheScreenStaysUnderwayWhileAnyDenyIsStillInFlight() throws {
        let rig = try makeReadyRig()
        rig.model.confirm()

        rig.backend.progress.send(["card-1": .authenticating, "card-2": .authenticating])
        XCTAssertEqual(rig.model.phase, .denying)
        rig.backend.progress.send(["card-1": .sent(.deny), "card-2": .sent(.deny)])
        XCTAssertEqual(rig.model.phase, .denying, "sent is not answered")
        rig.backend.progress.send(["card-1": .answered(.deny), "card-2": .sent(.deny)])
        XCTAssertEqual(rig.model.phase, .denying, "one card still waits for the host")
        XCTAssertEqual(rig.poster.noticeCount, 0)

        rig.backend.progress.send(["card-1": .answered(.deny), "card-2": .answered(.deny)])
        XCTAssertEqual(rig.model.phase, .finished)
        XCTAssertEqual(rig.poster.replacements.count, 1)
    }

    func testNoSecondNoticeIsPostedWhenProgressEmitsAgainAfterTheDenied() throws {
        let rig = try makeReadyRig()
        confirmAndSettle(rig, each: .answered(.deny))

        rig.backend.progress.send(["card-1": .answered(.deny), "card-2": .answered(.deny)])
        rig.backend.progress.send([:])
        rig.backend.progress.send(["card-1": .refused(.timedOut)])

        XCTAssertEqual(rig.poster.noticeCount, 1)
        XCTAssertEqual(rig.model.phase, .finished)
        XCTAssertEqual(rig.model.statusLine, "Denied from Ada's iPhone")
    }

    // MARK: - Face ID cancelled

    func testFaceIDCancelledBringsTheCardsBackAndPostsNothing() throws {
        let rig = try makeReadyRig()
        rig.model.confirm()
        rig.backend.progress.send(["card-1": .authenticating, "card-2": .authenticating])
        XCTAssertEqual(rig.model.phase, .denying)

        rig.backend.progress.send([:])   // the operator cancelled: no card is authenticating any more

        XCTAssertEqual(rig.model.phase, .ready)
        XCTAssertNil(rig.model.statusLine)
        XCTAssertEqual(rig.poster.noticeCount, 0)
        XCTAssertEqual(rig.model.cards.map { $0.card.cardId }, ["card-1", "card-2"])
    }

    func testAfterACancelTheOperatorCanPressTheButtonAgain() throws {
        let rig = try makeReadyRig()
        rig.model.confirm()
        rig.backend.progress.send(["card-1": .authenticating, "card-2": .authenticating])
        rig.backend.progress.send([:])

        rig.model.confirm()

        XCTAssertEqual(rig.backend.denyAllCalls.count, 2)
        XCTAssertEqual(rig.model.phase, .denying)
        rig.backend.progress.send(["card-1": .answered(.deny), "card-2": .answered(.deny)])
        XCTAssertEqual(rig.model.statusLine, "Denied from Ada's iPhone")
    }

    // MARK: - Answered by someone else

    func testAnsweredElsewhereNamesWhoAndPostsNothing() throws {
        let rig = try makeReadyRig(ids: ["card-1"])

        confirmAndSettle(rig, each: .answeredElsewhere(by: "Ada's iPad"), ids: ["card-1"])

        XCTAssertEqual(rig.model.phase, .finished)
        XCTAssertEqual(rig.model.statusLine, "Answered on Ada's iPad")
        XCTAssertEqual(rig.poster.noticeCount, 0, "nothing went wrong, so nothing is posted")
    }

    func testACardThatIsNoLongerWaitingIsAnsweredElsewhereOnTheHostAndPostsNothing() throws {
        let rig = try makeReadyRig(ids: ["card-1"])

        confirmAndSettle(rig, each: .refused(.notPending), ids: ["card-1"])

        XCTAssertEqual(rig.model.phase, .finished)
        XCTAssertEqual(rig.model.statusLine, "Answered on kobe")
        XCTAssertEqual(rig.poster.noticeCount, 0)
    }

    // MARK: - Failures: one line and exactly one notice

    /// Every body a notice may carry. A notice's body is one of these, whatever the request said.
    private let fixedBodies: Set<String> = [
        "Nothing was sent. The request is still waiting.", "Nothing was sent.", "The request was not denied.",
        "The request may still be waiting. Check on your Mac.",
        "It may have been denied, or may still be waiting. Check on your Mac.",
        "Nothing was denied.", "kobe",
        "Some requests are still waiting. Nothing was sent. The request is still waiting.",
        "Some requests are still waiting. The request was not denied.",
        "Some requests are still waiting. The request may still be waiting. Check on your Mac.",
        "Some requests are still waiting. It may have been denied, or may still be waiting. Check on your Mac.",
    ]

    func testEachFailureSaysWhichInOneNoticeAndOneLine() throws {
        let timedOut = "Not denied: the request on kobe timed out"
        let mayHave = "The deny may have reached kobe"
        let mayHaveBody = "It may have been denied, or may still be waiting. Check on your Mac."
        let cases: [(String, ApprovalChoiceState, String, String)] = [
            ("no connection", .notSent(.noConnection), "Not denied: kobe could not be reached",
             "Nothing was sent. The request is still waiting."),
            ("timed out by the host", .refused(.timedOut), timedOut, "The request was not denied."),
            ("expired by the host", .refused(.expired), timedOut, "The request was not denied."),
            ("approvals off", .refused(.approvalsOff), "Not denied: kobe refused it", "The request was not denied."),
            // The deny left the phone: it may have reached the Mac. Never "nothing was sent".
            ("may have reached", .notSent(.mayHaveReached), mayHave, mayHaveBody),
            ("transmitted, then ran out of time", .expired, mayHave, mayHaveBody),
            ("the host could not deliver it", .notSent(.couldNotDeliver), "Not denied: kobe could not deliver it",
             "The request may still be waiting. Check on your Mac."),
        ]
        for (what, state, words, body) in cases {
            let rig = try makeReadyRig(ids: ["card-1"])

            confirmAndSettle(rig, each: state, ids: ["card-1"])

            XCTAssertEqual(rig.model.phase, .finished, what)
            XCTAssertEqual(rig.model.statusLine, words, what)
            XCTAssertEqual(rig.poster.posted.count, 1, "exactly one notice: \(what)")
            XCTAssertEqual(rig.poster.posted.first?.title, words, what)
            XCTAssertEqual(rig.poster.posted.first?.body, body, what)
            XCTAssertTrue(fixedBodies.contains(body), what)
            XCTAssertTrue(rig.poster.replacements.isEmpty, "a failure never replaces the original: \(what)")

            // Progress moving again changes nothing and posts nothing more.
            rig.backend.progress.send(["card-1": state])
            rig.backend.progress.send([:])
            XCTAssertEqual(rig.poster.noticeCount, 1, "no second notice: \(what)")
        }
    }

    func testNothingWasSentIsSaidOnlyForAFailureBeforeAnythingWasTransmitted() throws {
        for state in [ApprovalChoiceState.notSent(.mayHaveReached), .expired, .notSent(.couldNotDeliver)] {
            let rig = try makeReadyRig(ids: ["card-1"])
            confirmAndSettle(rig, each: state, ids: ["card-1"])
            let words = [rig.model.statusLine, rig.poster.posted.first?.title, rig.poster.posted.first?.body,
                         rig.model.resultLine(forCard: "card-1")].compactMap { $0 }.joined(separator: " | ")
            XCTAssertFalse(words.localizedCaseInsensitiveContains("nothing was sent"), "\(state): \(words)")
            XCTAssertFalse(words.contains("could not be reached"), "\(state): \(words)")
            XCTAssertTrue(words.contains("Check on your Mac"), "\(state): \(words)")
        }
        let rig = try makeReadyRig(ids: ["card-1"])
        confirmAndSettle(rig, each: .notSent(.noConnection), ids: ["card-1"])
        XCTAssertTrue(rig.poster.posted.first?.body.contains("Nothing was sent") ?? false)
    }

    func testTheNoticeBodiesNeverCarryTheTextOfACard() throws {
        // Whatever a card says, no notice of any outcome carries a word of it.
        var object = try cardObjectWithCommand("rm -rf /secret-path --token=hunter2")
        object["card_id"] = "card-1"
        object["description"] = "secret-path description"
        let secret = try ApprovalCardFixtures.model(try ApprovalCardFixtures.consistent(object))
        let states: [ApprovalChoiceState] = [.notSent(.noConnection), .notSent(.mayHaveReached), .expired,
                                             .refused(.timedOut), .refused(.approvalsOff), .answered(.deny),
                                             .notSent(.couldNotDeliver)]
        for state in states {
            let rig = makeRig()
            rig.model.use(backend: rig.backend)
            rig.model.offer(cards: [secret])
            rig.model.confirm()
            rig.backend.progress.send(["card-1": .authenticating])
            rig.backend.progress.send(["card-1": state])
            for notice in rig.poster.posted + rig.poster.replacements {
                for text in [notice.title, notice.body] {
                    XCTAssertFalse(text.contains("secret-path") || text.contains("hunter2") || text.contains("rm -rf"), "\(state): \(text)")
                }
                XCTAssertTrue(fixedBodies.contains(notice.body), "body not in the fixed set: \(notice.body)")
            }
            XCTAssertEqual(rig.poster.noticeCount, 1, "\(state)")
        }
    }

    private func cardObjectWithCommand(_ command: String) throws -> [String: Any] {
        ApprovalCardFixtures.editingLines(try ApprovalCardFixtures.card("plain-bash")) { lines in
            lines[0]["segments"] = [["kind": "plain", "text": command]]
        }
    }

    func testEveryCardFailingTheSameWayIsStillOneNotice() throws {
        let rig = try makeReadyRig(ids: ["card-1", "card-2"])

        confirmAndSettle(rig, each: .notSent(.noConnection))

        XCTAssertEqual(rig.poster.posted.count, 1)
        XCTAssertEqual(rig.model.statusLine, "Not denied: kobe could not be reached")
    }

    func testTheCardsAllDisappearingBeforeTheButtonIsPressedPostsOneNothingWaitingNotice() throws {
        let rig = try makeReadyRig()

        rig.model.offer(cards: [])
        rig.model.offer(cards: [])

        XCTAssertEqual(rig.model.phase, .finished)
        XCTAssertEqual(rig.model.statusLine, "Not denied: nothing is waiting on kobe for this device")
        XCTAssertEqual(rig.poster.posted.count, 1)
        XCTAssertTrue(rig.backend.denyAllCalls.isEmpty)
    }

    // MARK: - Looking

    func testNoCardsWithinTheWaitWhileDisconnectedPostsOneCouldNotBeReachedNotice() async throws {
        let rig = makeRig(waitTimeout: 0.05, connected: false)

        rig.model.use(backend: rig.backend)
        await actEventually("the wait ends") { rig.model.phase == .finished }

        XCTAssertEqual(rig.model.statusLine, "Not denied: kobe could not be reached")
        XCTAssertEqual(rig.poster.posted.count, 1)
        XCTAssertEqual(rig.poster.posted.first?.title, "Not denied: kobe could not be reached")
        XCTAssertTrue(rig.poster.posted.first?.body.contains("still waiting") ?? false)
        XCTAssertTrue(rig.backend.denyAllCalls.isEmpty)
    }

    func testNoCardsWithinTheWaitWhileConnectedSaysTheyDidNotLoadNotThatNothingIsWaiting() async throws {
        // The primary said the item still waits (a gone item never gets here): the cards were just slow.
        let rig = makeRig(waitTimeout: 0.05, connected: true)

        rig.model.use(backend: rig.backend)
        await actEventually("the wait ends") { rig.model.phase == .finished }

        XCTAssertEqual(rig.model.statusLine, "Not denied: the request on kobe did not load in time")
        XCTAssertEqual(rig.poster.posted.count, 1)
        XCTAssertEqual(rig.poster.posted.first?.title, "Not denied: the request on kobe did not load in time")
        XCTAssertEqual(rig.poster.posted.first?.body, "Nothing was sent. The request is still waiting.")
        XCTAssertTrue(rig.backend.denyAllCalls.isEmpty)
    }

    func testCardsThatArriveWithinTheWaitCancelItSoNoNoticeIsEverPosted() async throws {
        let rig = makeRig(waitTimeout: 0.05, connected: false)
        rig.model.use(backend: rig.backend)
        rig.model.offer(cards: [try card("card-1")])
        XCTAssertEqual(rig.model.phase, .ready)

        // Well past the wait: the screen is still the cards, and nothing was posted.
        try await Task.sleep(nanoseconds: 300_000_000)

        XCTAssertEqual(rig.model.phase, .ready)
        XCTAssertEqual(rig.poster.noticeCount, 0)
    }

    func testARouteThatCouldNotBeFoundPostsOneNoticeSayingWhy() {
        let unreachable = makeRig()
        unreachable.model.refuse(.unreachable)
        XCTAssertEqual(unreachable.model.statusLine, "Not denied: kobe could not be reached")
        XCTAssertEqual(unreachable.poster.posted.count, 1)
        XCTAssertEqual(unreachable.poster.posted.first?.title, "Not denied: kobe could not be reached")

        let unresolved = makeRig()
        unresolved.model.refuse(.unresolved)
        XCTAssertEqual(unresolved.model.statusLine, "Not denied: could not tell which session on kobe is asking")
        XCTAssertEqual(unresolved.poster.posted.count, 1)
        XCTAssertEqual(unresolved.poster.posted.first?.body, "Nothing was sent.")
    }

    func testAnItemThatEndedShowsHowItEndedAndSignsNothing() {
        let at = Date()
        let cases: [(PushEndedWire, String, Bool)] = [
            (PushEndedWire(how: .answered, byDevice: "Ada's iPad", at: at), "Answered from Ada's iPad", false),
            (PushEndedWire(how: .answered, byHost: "kobe", at: at), "Answered on kobe", false),
            (PushEndedWire(how: .dismissed, byDevice: "Ada's iPad", at: at), "Dismissed from Ada's iPad", false),
            (PushEndedWire(how: .timedOut, at: at), "Timed out", true),
            (PushEndedWire(how: .cancelled, at: at), "Cancelled", true),
            (PushEndedWire(how: .ended, at: at), "Ended on kobe", true),
        ]
        for (ended, line, posts) in cases {
            let rig = makeRig()
            rig.model.refuse(ended: ended)
            XCTAssertEqual(rig.model.phase, .finished, line)
            // The names in an ending line are forced left to right (U+202D ... U+202C): compare the words.
            func plain(_ text: String?) -> String? { text.map { $0.filter { !"\u{202D}\u{202C}".contains($0) } } }
            XCTAssertEqual(plain(rig.model.statusLine), line)
            XCTAssertEqual(rig.poster.posted.count, posts ? 1 : 0, line)
            if posts {
                XCTAssertEqual(plain(rig.poster.posted.first?.title), line)
                XCTAssertEqual(rig.poster.posted.first?.body, "Nothing was denied.")
            }
            XCTAssertTrue(rig.poster.replacements.isEmpty)
            rig.model.confirm()
            XCTAssertTrue(rig.backend.denyAllCalls.isEmpty)
        }
    }

    func testARouteFailureAfterTheCardsAreOnScreenChangesNothing() throws {
        let rig = try makeReadyRig()

        rig.model.refuse(.unreachable)
        rig.model.refuse(ended: PushEndedWire(how: .timedOut, at: Date()))

        XCTAssertEqual(rig.model.phase, .ready)
        XCTAssertEqual(rig.poster.noticeCount, 0)
    }

    func testAnEarlyWaitEndAfterAFailureDoesNotPostASecondNotice() async throws {
        let rig = makeRig(waitTimeout: 0.05, connected: false)
        rig.model.use(backend: rig.backend)
        rig.model.refuse(.unreachable)
        XCTAssertEqual(rig.poster.posted.count, 1)

        try await Task.sleep(nanoseconds: 300_000_000)

        XCTAssertEqual(rig.poster.noticeCount, 1, "the wait that was running is over once the screen finished")
    }

    // MARK: - A deny that never gets a result

    func testADenyThatStaysSentStopsWaitingAtTheSignedAnswersOwnExpiryAndSaysItMayHaveReached() async throws {
        let sleeper = ManualSleeper()
        let rig = makeRig(sleeper: sleeper, answerBound: 65)
        rig.model.use(backend: rig.backend)
        rig.model.offer(cards: [try card("card-1"), try card("card-2")])
        rig.model.confirm()
        rig.backend.progress.send(["card-1": .authenticating, "card-2": .authenticating])
        XCTAssertFalse(sleeper.requested.contains(65), "Face ID has no bound of its own: nothing is signed yet")
        rig.backend.progress.send(["card-1": .sent(.deny), "card-2": .sent(.deny)])
        await actEventually("the bound is armed") { sleeper.requested.contains(65) }
        XCTAssertEqual(rig.model.phase, .denying)

        sleeper.fire(65)
        await actEventually("the screen lets go") { rig.model.phase == .finished }

        XCTAssertEqual(rig.model.statusLine, "The deny may have reached kobe")
        XCTAssertEqual(rig.poster.posted.count, 1)
        XCTAssertEqual(rig.poster.posted.first?.body, "It may have been denied, or may still be waiting. Check on your Mac.")
        XCTAssertEqual(rig.model.resultLine(forCard: "card-1"), "The deny may have reached kobe")

        // A result arriving after that changes nothing.
        rig.backend.progress.send(["card-1": .answered(.deny), "card-2": .answered(.deny)])
        XCTAssertEqual(rig.poster.noticeCount, 1)
        XCTAssertEqual(rig.model.statusLine, "The deny may have reached kobe")
    }

    func testTheBoundIsTheApproveWindowPlusFiveSeconds() {
        XCTAssertEqual(DenyAllModel.answerWait, Double(ActClock.approveWindow.components.seconds) + 5)
    }

    func testAResultBeforeTheBoundCancelsItSoItNeverPostsASecondNotice() async throws {
        let sleeper = ManualSleeper()
        let rig = makeRig(sleeper: sleeper)
        rig.model.use(backend: rig.backend)
        rig.model.offer(cards: [try card("card-1")])
        rig.model.confirm()
        rig.backend.progress.send(["card-1": .sent(.deny)])
        await actEventually("the bound is armed") { sleeper.requested.contains(65) }
        rig.backend.progress.send(["card-1": .answered(.deny)])
        XCTAssertEqual(rig.model.phase, .finished)

        sleeper.fire(65)
        await actSettle()

        XCTAssertEqual(rig.poster.noticeCount, 1)
        XCTAssertEqual(rig.model.statusLine, "Denied from Ada's iPhone")
    }

    func testCloseWorksOnceTheBoundEndsSoTheScreenIsNeverStuck() async throws {
        // The screen disables Cancel, Deny and swipe-to-dismiss only while `phase == .denying`.
        let sleeper = ManualSleeper()
        let rig = makeRig(sleeper: sleeper)
        rig.model.use(backend: rig.backend)
        rig.model.offer(cards: [try card("card-1")])
        rig.model.confirm()
        rig.backend.progress.send(["card-1": .sent(.deny)])
        await actEventually("armed") { sleeper.requested.contains(65) }
        XCTAssertEqual(rig.model.phase, .denying)

        sleeper.fire(65)
        await actEventually("finished") { rig.model.phase == .finished }

        XCTAssertNotEqual(rig.model.phase, .denying)
    }

    // MARK: - The wait for cards of an item that still waits

    func testTheCardWaitForAnItemThatStillWaitsIsTwentySeconds() {
        XCTAssertEqual(DenyAllModel.cardWait, 20)
    }

    func testCardsThatTakeLongerThanTheOldThreeSecondsStillArrive() async throws {
        let sleeper = ManualSleeper()
        let rig = makeRig(waitTimeout: DenyAllModel.cardWait, sleeper: sleeper)
        rig.model.use(backend: rig.backend)
        await actEventually("the wait is armed") { sleeper.requested.contains(20) }

        sleeper.fire(3)   // nothing is waiting on a 3 s timer any more
        await actSettle()
        XCTAssertEqual(rig.model.phase, .looking)

        rig.model.offer(cards: [try card("card-1")])
        XCTAssertEqual(rig.model.phase, .ready)
        XCTAssertEqual(rig.poster.noticeCount, 0)
    }

    // MARK: - Some denied, some not

    func testSomeDeniedAndOneFailedSaysDeniedNOfMAndReplacesTheOriginal() throws {
        let rig = try makeReadyRig(ids: ["card-1", "card-2", "card-3"])
        rig.model.confirm()
        rig.backend.progress.send(["card-1": .authenticating, "card-2": .authenticating, "card-3": .authenticating])
        rig.backend.progress.send(["card-1": .answered(.deny), "card-2": .expired, "card-3": .answered(.deny)])

        XCTAssertEqual(rig.model.phase, .finished)
        XCTAssertEqual(rig.model.statusLine, "Denied 2 of 3. The deny may have reached kobe")
        XCTAssertEqual(rig.poster.replacedItems, ["approval-item-1"], "the original is replaced")
        XCTAssertEqual(rig.poster.replacements.first?.title, "Denied 2 of 3")
        XCTAssertEqual(rig.poster.replacements.first?.body,
                       "Some requests are still waiting. It may have been denied, or may still be waiting. Check on your Mac.")
        XCTAssertTrue(rig.poster.posted.isEmpty)
        XCTAssertEqual(rig.model.resultLine(forCard: "card-1"), "Denied from Ada's iPhone")
        XCTAssertEqual(rig.model.resultLine(forCard: "card-2"), "The deny may have reached kobe")
    }

    func testTheFailureReportedIsAlwaysTheFirstInCardOrderNotADictionaryAccident() throws {
        for _ in 0..<25 {
            let rig = try makeReadyRig(ids: ["card-1", "card-2", "card-3", "card-4"])
            rig.model.confirm()
            rig.backend.progress.send(["card-1": .authenticating, "card-2": .authenticating,
                                       "card-3": .authenticating, "card-4": .authenticating])
            rig.backend.progress.send(["card-1": .answered(.deny), "card-2": .refused(.approvalsOff),
                                       "card-3": .notSent(.mayHaveReached), "card-4": .refused(.timedOut)])

            XCTAssertEqual(rig.model.statusLine, "Denied 1 of 4. Not denied: kobe refused it")
        }
        for _ in 0..<25 {
            let rig = try makeReadyRig(ids: ["card-1", "card-2"])
            rig.model.confirm()
            rig.backend.progress.send(["card-1": .authenticating, "card-2": .authenticating])
            rig.backend.progress.send(["card-1": .refused(.timedOut), "card-2": .notSent(.noConnection)])
            XCTAssertEqual(rig.model.statusLine, "Not denied: the request on kobe timed out")
        }
    }
}
