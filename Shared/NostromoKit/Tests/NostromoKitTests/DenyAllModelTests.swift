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
//   - anything that stops a deny says so on screen and in exactly ONE local notification, never again.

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

    private func makeRig(waitTimeout: TimeInterval = 30, connected: Bool = true) -> Rig {
        let backend = FakeDenyBackend()
        let poster = RecordingPoster()
        let link = ConnectionFlag(connected)
        let payload = PushPayload(item: "approval-item-1", kind: .approval, host: host)
        let model = DenyAllModel(payload: payload, deviceName: device, poster: poster,
                                 isConnected: { link.connected }, waitTimeout: waitTimeout)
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
        rig.model.attach(backend: rig.backend)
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
        rig.model.attach(backend: rig.backend)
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
        for reachable in [true, false] {
            let rig = makeRig()
            rig.model.routeFailed(reachable: reachable)
            XCTAssertEqual(rig.model.phase, .finished)
            rig.model.confirm()
            XCTAssertTrue(rig.backend.denyAllCalls.isEmpty, "reachable \(reachable)")
        }
    }

    func testPressingTheButtonBeforeTheCardsAreOnScreenDoesNothing() throws {
        let rig = makeRig()
        rig.model.confirm()                       // nothing attached yet
        XCTAssertEqual(rig.model.phase, .looking)

        rig.model.attach(backend: rig.backend)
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

    func testEachFailureSaysWhichInOneNoticeAndOneLine() throws {
        let timedOut = "Not denied: the request on kobe timed out"
        let cases: [(String, ApprovalChoiceState, String)] = [
            ("no connection", .notSent(.noConnection), "Not denied: kobe could not be reached"),
            ("timed out by the host", .refused(.timedOut), timedOut),
            ("expired by the host", .refused(.expired), timedOut),
            ("expired at the phone", .expired, timedOut),
            ("approvals off", .refused(.approvalsOff), "Not denied: kobe refused it"),
        ]
        for (what, state, words) in cases {
            let rig = try makeReadyRig(ids: ["card-1"])

            confirmAndSettle(rig, each: state, ids: ["card-1"])

            XCTAssertEqual(rig.model.phase, .finished, what)
            XCTAssertEqual(rig.model.statusLine, words, what)
            XCTAssertEqual(rig.poster.posted.count, 1, "exactly one notice: \(what)")
            XCTAssertEqual(rig.poster.posted.first?.title, words, what)
            XCTAssertFalse(rig.poster.posted.first?.body.isEmpty ?? true, what)
            XCTAssertTrue(rig.poster.replacements.isEmpty, "a failure never replaces the original: \(what)")

            // Progress moving again changes nothing and posts nothing more.
            rig.backend.progress.send(["card-1": state])
            rig.backend.progress.send([:])
            XCTAssertEqual(rig.poster.noticeCount, 1, "no second notice: \(what)")
        }
    }

    func testAnUnreachableFailureSaysTheRequestIsStillWaiting() throws {
        let rig = try makeReadyRig(ids: ["card-1"])

        confirmAndSettle(rig, each: .notSent(.noConnection), ids: ["card-1"])

        let body = try XCTUnwrap(rig.poster.posted.first?.body)
        XCTAssertTrue(body.contains("still waiting"), body)
        XCTAssertTrue(body.contains("Nothing was sent"), body)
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

        rig.model.attach(backend: rig.backend)
        await actEventually("the wait ends") { rig.model.phase == .finished }

        XCTAssertEqual(rig.model.statusLine, "Not denied: kobe could not be reached")
        XCTAssertEqual(rig.poster.posted.count, 1)
        XCTAssertEqual(rig.poster.posted.first?.title, "Not denied: kobe could not be reached")
        XCTAssertTrue(rig.poster.posted.first?.body.contains("still waiting") ?? false)
        XCTAssertTrue(rig.backend.denyAllCalls.isEmpty)
    }

    func testNoCardsWithinTheWaitWhileConnectedPostsOneNothingIsWaitingNotice() async throws {
        let rig = makeRig(waitTimeout: 0.05, connected: true)

        rig.model.attach(backend: rig.backend)
        await actEventually("the wait ends") { rig.model.phase == .finished }

        XCTAssertEqual(rig.model.statusLine, "Not denied: nothing is waiting on kobe for this device")
        XCTAssertEqual(rig.poster.posted.count, 1)
        XCTAssertEqual(rig.poster.posted.first?.title, "Not denied: nothing is waiting on kobe for this device")
        XCTAssertTrue(rig.backend.denyAllCalls.isEmpty)
    }

    func testCardsThatArriveWithinTheWaitCancelItSoNoNoticeIsEverPosted() async throws {
        let rig = makeRig(waitTimeout: 0.05, connected: false)
        rig.model.attach(backend: rig.backend)
        rig.model.offer(cards: [try card("card-1")])
        XCTAssertEqual(rig.model.phase, .ready)

        // Well past the wait: the screen is still the cards, and nothing was posted.
        try await Task.sleep(nanoseconds: 300_000_000)

        XCTAssertEqual(rig.model.phase, .ready)
        XCTAssertEqual(rig.poster.noticeCount, 0)
    }

    func testARouteThatCouldNotBeFoundPostsOneNoticeSayingWhy() {
        let unreachable = makeRig()
        unreachable.model.routeFailed(reachable: false)
        XCTAssertEqual(unreachable.model.statusLine, "Not denied: kobe could not be reached")
        XCTAssertEqual(unreachable.poster.posted.count, 1)
        XCTAssertEqual(unreachable.poster.posted.first?.title, "Not denied: kobe could not be reached")

        let unresolved = makeRig()
        unresolved.model.routeFailed(reachable: true)
        XCTAssertEqual(unresolved.model.statusLine, "Not denied: could not tell which session on kobe is asking")
        XCTAssertEqual(unresolved.poster.posted.count, 1)
    }

    func testARouteFailureAfterTheCardsAreOnScreenChangesNothing() throws {
        let rig = try makeReadyRig()

        rig.model.routeFailed(reachable: false)

        XCTAssertEqual(rig.model.phase, .ready)
        XCTAssertEqual(rig.poster.noticeCount, 0)
    }

    func testAnEarlyWaitEndAfterAFailureDoesNotPostASecondNotice() async throws {
        let rig = makeRig(waitTimeout: 0.05, connected: false)
        rig.model.attach(backend: rig.backend)
        rig.model.routeFailed(reachable: false)
        XCTAssertEqual(rig.poster.posted.count, 1)

        try await Task.sleep(nanoseconds: 300_000_000)

        XCTAssertEqual(rig.poster.noticeCount, 1, "the wait that was running is over once the screen finished")
    }
}
