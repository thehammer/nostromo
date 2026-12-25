// NostromoKit — ApprovalSequenceTests.swift
//
// "One card at a time, the oldest first; the rest wait their turn." What these guard (`ApprovalSequence`):
//   * one answerable prompt is the current one ("1 of 1"); several are numbered in the order the cards
//     are held (oldest first): the first is current, the others are "Next: k of n";
//   * a stall that does not wait, or has no held card, or whose gate is not open, is `.elsewhere` and is
//     not counted: it never takes a number and never shifts the others;
//   * when the current one is answered or ends the numbering closes up: the next becomes current and
//     the total drops by one;
//   * a card that arrives later never changes which one is current, and the result does not depend on
//     the order the stalls are listed in (the store lists them newest first), nor on being asked twice;
//   * a Deny-only card is an answerable prompt like any other;
//   * the words: the "Next" row's sentence and the "k of n" label (none for a lone card);
//   * through `HostedChatStore`: when the current card's stall is answered, denied or withdrawn, the
//     next card becomes `currentApprovalCard`.

import XCTest
@testable import NostromoKit

final class ApprovalSequenceTests: XCTestCase {

    private let base: UInt64 = 1_733_400_000_000

    private func stall(_ id: String, _ state: StallState = .waiting) -> ApprovalStall {
        ApprovalStall(stallId: "stall-\(id)", tool: "Bash", target: "ls", state: state)
    }

    private func card(_ id: String, ageRank: UInt64, denyOnly: String? = nil) throws -> ApprovalCardWire {
        var card = try ApprovalCardFixtures.card("plain-bash")
        card["card_id"] = id
        card["stall_id"] = "stall-\(id)"
        card["created_at_ms"] = base + ageRank * 10_000
        if let denyOnly { card["deny_only"] = denyOnly }
        return try ApprovalCardFixtures.wire(card)
    }

    private func places(_ stalls: [ApprovalStall], _ cards: [ApprovalCardWire],
                        gate: ApprovalsGate = .open) -> [String: ApprovalSequence.Place] {
        ApprovalSequence.places(stalls: stalls, waitingCards: cards, gate: gate)
    }

    // MARK: - How many are answerable

    func testOneAnswerablePromptIsTheCurrentOneOfOne() throws {
        let result = places([stall("a")], [try card("a", ageRank: 1)])

        XCTAssertEqual(result["stall-a"], .current(position: 1, of: 1))
    }

    func testTwoAnswerablePromptsAreCurrentAndNext() throws {
        let result = places([stall("b"), stall("a")], [try card("a", ageRank: 1), try card("b", ageRank: 2)])

        XCTAssertEqual(result["stall-a"], .current(position: 1, of: 2))
        XCTAssertEqual(result["stall-b"], .next(position: 2, of: 2))
    }

    func testThreeAnswerablePromptsAreNumberedOldestFirst() throws {
        let stalls = [stall("c"), stall("b"), stall("a")]
        let cards = [try card("a", ageRank: 1), try card("b", ageRank: 2), try card("c", ageRank: 3)]

        let result = places(stalls, cards)

        XCTAssertEqual(result["stall-a"], .current(position: 1, of: 3))
        XCTAssertEqual(result["stall-b"], .next(position: 2, of: 3))
        XCTAssertEqual(result["stall-c"], .next(position: 3, of: 3))
    }

    func testEveryStallGetsAPlaceEvenWhenNothingIsAnswerable() {
        let result = places([stall("a"), stall("b")], [])

        XCTAssertEqual(result, ["stall-a": .elsewhere, "stall-b": .elsewhere])
    }

    func testNoStallsMeansNoPlaces() {
        XCTAssertTrue(places([], []).isEmpty)
    }

    // MARK: - What is not answerable here

    func testAStallWithoutAHeldCardIsElsewhereAndTakesNoNumber() throws {
        // "x" waits but this phone holds no card for it (another device's, or the host's own prompt).
        let stalls = [stall("c"), stall("x"), stall("b"), stall("a")]
        let cards = [try card("a", ageRank: 1), try card("b", ageRank: 2), try card("c", ageRank: 3)]

        let result = places(stalls, cards)

        XCTAssertEqual(result["stall-x"], .elsewhere)
        XCTAssertEqual(result["stall-a"], .current(position: 1, of: 3))
        XCTAssertEqual(result["stall-b"], .next(position: 2, of: 3))
        XCTAssertEqual(result["stall-c"], .next(position: 3, of: 3))
    }

    func testAStallThatNoLongerWaitsIsElsewhereAndDoesNotCount() throws {
        let stalls = [stall("c"), stall("b", .approved), stall("a")]
        let cards = [try card("a", ageRank: 1), try card("b", ageRank: 2), try card("c", ageRank: 3)]

        let result = places(stalls, cards)

        XCTAssertEqual(result["stall-b"], .elsewhere)
        XCTAssertEqual(result["stall-a"], .current(position: 1, of: 2))
        XCTAssertEqual(result["stall-c"], .next(position: 2, of: 2))
    }

    func testADeniedStallIsElsewhereToo() throws {
        let result = places([stall("a", .denied)], [try card("a", ageRank: 1)])

        XCTAssertEqual(result["stall-a"], .elsewhere)
    }

    func testAnUnknownStateIsNeverAnswerable() throws {
        let result = places([stall("a", .unknown)], [try card("a", ageRank: 1)])

        XCTAssertEqual(result["stall-a"], .elsewhere)
    }

    func testWhenTheGateIsNotOpenEveryRowIsElsewhere() throws {
        let stalls = [stall("b"), stall("a")]
        let cards = [try card("a", ageRank: 1), try card("b", ageRank: 2)]

        for gate in [ApprovalsGate.switchedOff, .notAccepted, .focusClosed, .unknown] {
            let result = places(stalls, cards, gate: gate)

            XCTAssertEqual(result, ["stall-a": .elsewhere, "stall-b": .elsewhere], "gate \(gate)")
            XCTAssertNil(ApprovalSequence.currentCardId(stalls: stalls, waitingCards: cards, gate: gate), "gate \(gate)")
        }
    }

    // MARK: - The numbering closes up

    func testWhenTheCurrentOneIsAnsweredTheNextBecomesTheCurrentOneAndTheTotalDrops() throws {
        let a = try card("a", ageRank: 1), b = try card("b", ageRank: 2), c = try card("c", ageRank: 3)
        let before = places([stall("c"), stall("b"), stall("a")], [a, b, c])
        XCTAssertEqual(before["stall-a"], .current(position: 1, of: 3))

        // "a" is answered: its stall ends and its card is no longer among the waiting ones.
        let after = places([stall("c"), stall("b"), stall("a", .approved)], [b, c])

        XCTAssertEqual(after["stall-a"], .elsewhere)
        XCTAssertEqual(after["stall-b"], .current(position: 1, of: 2))
        XCTAssertEqual(after["stall-c"], .next(position: 2, of: 2))
    }

    func testWhenOnlyOneIsLeftItIsTheCurrentOneOfOne() throws {
        let b = try card("b", ageRank: 2)

        let result = places([stall("b"), stall("a", .denied)], [b])

        XCTAssertEqual(result["stall-b"], .current(position: 1, of: 1))
    }

    func testAStallThatEndsWhileItsCardIsStillListedStillDoesNotCount() throws {
        // The card is kept on screen for its outcome but the stall is over: never current again.
        let a = try card("a", ageRank: 1), b = try card("b", ageRank: 2)

        let result = places([stall("b"), stall("a", .approved)], [a, b])

        XCTAssertEqual(result["stall-a"], .elsewhere)
        XCTAssertEqual(result["stall-b"], .current(position: 1, of: 1))
    }

    // MARK: - Stability

    func testACardThatArrivesLaterNeverChangesWhichOneIsCurrent() throws {
        let a = try card("a", ageRank: 1), b = try card("b", ageRank: 2)
        let first = places([stall("b"), stall("a")], [a, b])
        XCTAssertEqual(first["stall-a"], .current(position: 1, of: 2))

        let c = try card("c", ageRank: 3)   // newer, appended after the others
        let second = places([stall("c"), stall("b"), stall("a")], [a, b, c])

        XCTAssertEqual(second["stall-a"], .current(position: 1, of: 3), "still the oldest")
        XCTAssertEqual(second["stall-b"], .next(position: 2, of: 3))
        XCTAssertEqual(second["stall-c"], .next(position: 3, of: 3))
        XCTAssertEqual(ApprovalSequence.currentCardId(stalls: [stall("c"), stall("b"), stall("a")],
                                                      waitingCards: [a, b, c], gate: .open), "a")
    }

    func testTheSameInputsGiveTheSameAnswerEveryTime() throws {
        let stalls = [stall("c"), stall("b"), stall("a")]
        let cards = [try card("a", ageRank: 1), try card("b", ageRank: 2), try card("c", ageRank: 3)]

        let first = places(stalls, cards)

        for _ in 0..<5 { XCTAssertEqual(places(stalls, cards), first) }
    }

    func testTheOrderTheStallsAreListedInDoesNotChangeTheNumbering() throws {
        let cards = [try card("a", ageRank: 1), try card("b", ageRank: 2), try card("c", ageRank: 3)]
        let newestFirst = [stall("c"), stall("b"), stall("a")]
        let oldestFirst = [stall("a"), stall("b"), stall("c")]
        let shuffled = [stall("b"), stall("c"), stall("a")]

        let expected = places(newestFirst, cards)

        XCTAssertEqual(places(oldestFirst, cards), expected)
        XCTAssertEqual(places(shuffled, cards), expected)
    }

    func testTwoCardsHeldForTheSameStallTakeOneNumber() throws {
        var first = try ApprovalCardFixtures.card("plain-bash")
        first["card_id"] = "a1"; first["stall_id"] = "stall-a"; first["created_at_ms"] = base
        var second = first
        second["card_id"] = "a2"; second["created_at_ms"] = base + 1_000
        let cards = [try ApprovalCardFixtures.wire(first), try ApprovalCardFixtures.wire(second), try card("b", ageRank: 2)]

        let result = places([stall("b"), stall("a")], cards)

        XCTAssertEqual(result["stall-a"], .current(position: 1, of: 2))
        XCTAssertEqual(result["stall-b"], .next(position: 2, of: 2))
    }

    // MARK: - Deny-only cards

    func testADenyOnlyCardCountsLikeAnyOther() throws {
        let denyOnly = try card("a", ageRank: 1, denyOnly: "secret")
        let plain = try card("b", ageRank: 2)

        let result = places([stall("b"), stall("a")], [denyOnly, plain])

        XCTAssertEqual(result["stall-a"], .current(position: 1, of: 2), "a Deny-only card is current when it is the oldest")
        XCTAssertEqual(result["stall-b"], .next(position: 2, of: 2))

        let reversed = places([stall("b"), stall("a")], [try card("b", ageRank: 1, denyOnly: "secret"), try card("a", ageRank: 2)])
        XCTAssertEqual(reversed["stall-b"], .current(position: 1, of: 2))
        XCTAssertEqual(reversed["stall-a"], .next(position: 2, of: 2), "and it is not skipped over when it is the older one")
    }

    // MARK: - The current card's id

    func testTheCurrentCardIdIsTheOldestAnswerableCard() throws {
        let cards = [try card("a", ageRank: 1), try card("b", ageRank: 2)]

        XCTAssertEqual(ApprovalSequence.currentCardId(stalls: [stall("b"), stall("a")], waitingCards: cards, gate: .open), "a")
    }

    func testTheCurrentCardIdSkipsACardWhoseStallEnded() throws {
        let cards = [try card("a", ageRank: 1), try card("b", ageRank: 2)]

        XCTAssertEqual(ApprovalSequence.currentCardId(stalls: [stall("b"), stall("a", .approved)], waitingCards: cards,
                                                      gate: .open), "b")
    }

    func testTheCurrentCardIdIsNilWhenNothingIsAnswerable() throws {
        XCTAssertNil(ApprovalSequence.currentCardId(stalls: [stall("a")], waitingCards: [], gate: .open))
        XCTAssertNil(ApprovalSequence.currentCardId(stalls: [], waitingCards: [], gate: .open))
        XCTAssertNil(ApprovalSequence.currentCardId(stalls: [stall("a", .approved)], waitingCards: [try card("a", ageRank: 1)],
                                                    gate: .open))
    }

    // MARK: - Words

    func testTheNextRowSaysWhichOneItIsAndToAnswerTheOneAboveFirst() {
        XCTAssertEqual(ApprovalSequence.nextText(position: 2, of: 3), "Next: 2 of 3. Answer the one above first.")
        XCTAssertEqual(ApprovalSequence.nextText(position: 3, of: 3), "Next: 3 of 3. Answer the one above first.")
    }

    func testTheCurrentCardIsNumberedOnlyWhenThereIsMoreThanOne() {
        XCTAssertNil(ApprovalSequence.positionLabel(position: 1, of: 1))
        XCTAssertEqual(ApprovalSequence.positionLabel(position: 1, of: 2), "1 of 2")
        XCTAssertEqual(ApprovalSequence.positionLabel(position: 1, of: 3), "1 of 3")
    }
}

// MARK: - Through the chat store

@MainActor
final class ApprovalSequenceStoreTests: XCTestCase {

    private let base: UInt64 = 1_733_400_000_000

    private struct Rig {
        let store: HostedChatStore
        let transport: ChatFakeTransport
    }

    private func makeRig() -> Rig {
        let transport = ChatFakeTransport()
        let scheduler = ChatTestScheduler()
        let store = HostedChatStore(host: "kobe", tag: "cody-1", client: transport, cache: nil,
                                    connected: true, hostPresent: true,
                                    now: { Date(timeIntervalSince1970: 1_800_000_000) },
                                    schedule: { delay, action in scheduler.schedule(delay, action) },
                                    wantsApprovalCards: { true }, layoutExecutor: .inline)
        store.open()
        return Rig(store: store, transport: transport)
    }

    private func deliver(_ object: [String: Any], _ rig: Rig) async throws {
        let data = try JSONSerialization.data(withJSONObject: object)
        rig.transport.frames.send(ServerMsg.decodeHosted(from: data))
        await actPump()
    }

    private func openGate(_ rig: Rig) async throws {
        try await deliver(["type": "session_device_gate", "tag": "cody-1", "host": "kobe", "open": true,
                           "approvals": "open"], rig)
    }

    /// A waiting prompt with its card; `rank` orders their ages.
    private func prompt(_ rig: Rig, _ id: String, rank: UInt64) async throws {
        try await deliver(["type": "session_approval_stall", "tag": "cody-1", "host": "kobe",
                           "stall_id": "stall-\(id)", "tool": "Bash", "target": "ls", "state": "waiting"], rig)
        var card = try ApprovalCardFixtures.card("plain-bash")
        card["card_id"] = id
        card["stall_id"] = "stall-\(id)"
        card["created_at_ms"] = base + rank * 10_000
        try await deliver(["type": "session_approval_card", "tag": "cody-1", "host": "kobe", "card": card], rig)
    }

    private func end(_ rig: Rig, _ id: String, _ state: String) async throws {
        try await deliver(["type": "session_approval_stall", "tag": "cody-1", "host": "kobe",
                           "stall_id": "stall-\(id)", "tool": "Bash", "target": "ls", "state": state], rig)
    }

    private func places(_ rig: Rig) -> [String: ApprovalSequence.Place] {
        ApprovalSequence.places(stalls: rig.store.stalls, waitingCards: rig.store.waitingApprovalCards,
                                gate: rig.store.approvalsGate)
    }

    func testTheOldestHeldCardIsCurrentWhateverOrderThePromptsArrivedIn() async throws {
        let rig = makeRig()
        try await openGate(rig)
        try await prompt(rig, "newer", rank: 2)
        try await prompt(rig, "older", rank: 1)

        XCTAssertEqual(rig.store.currentApprovalCard?.cardId, "older")
        XCTAssertEqual(places(rig)["stall-older"], .current(position: 1, of: 2))
        XCTAssertEqual(places(rig)["stall-newer"], .next(position: 2, of: 2))
    }

    func testWhenTheCurrentPromptIsAnsweredTheNextCardBecomesCurrent() async throws {
        let rig = makeRig()
        try await openGate(rig)
        try await prompt(rig, "a", rank: 1)
        try await prompt(rig, "b", rank: 2)
        XCTAssertEqual(rig.store.currentApprovalCard?.cardId, "a")

        try await end(rig, "a", "approved")

        XCTAssertEqual(rig.store.currentApprovalCard?.cardId, "b")
        XCTAssertEqual(places(rig)["stall-b"], .current(position: 1, of: 1))
    }

    func testWhenTheCurrentPromptIsDeniedOrWithdrawnTheNextCardBecomesCurrent() async throws {
        // A prompt that timed out or was withdrawn ends as a denial on the wire: the same path.
        let rig = makeRig()
        try await openGate(rig)
        try await prompt(rig, "a", rank: 1)
        try await prompt(rig, "b", rank: 2)
        try await prompt(rig, "c", rank: 3)

        try await end(rig, "a", "denied")

        XCTAssertEqual(rig.store.currentApprovalCard?.cardId, "b")
        XCTAssertEqual(places(rig)["stall-b"], .current(position: 1, of: 2))
        XCTAssertEqual(places(rig)["stall-c"], .next(position: 2, of: 2))

        try await end(rig, "b", "denied")

        XCTAssertEqual(rig.store.currentApprovalCard?.cardId, "c")
        XCTAssertEqual(places(rig)["stall-c"], .current(position: 1, of: 1))
    }

    func testANewCardArrivingLaterDoesNotTakeOverFromTheCurrentOne() async throws {
        let rig = makeRig()
        try await openGate(rig)
        try await prompt(rig, "a", rank: 1)

        try await prompt(rig, "b", rank: 2)

        XCTAssertEqual(rig.store.currentApprovalCard?.cardId, "a")
        XCTAssertEqual(places(rig)["stall-a"], .current(position: 1, of: 2))
    }

    func testPromptsAreNotAnswerableUntilTheGateIsOpen() async throws {
        let rig = makeRig()
        try await prompt(rig, "a", rank: 1)

        XCTAssertEqual(places(rig)["stall-a"], .elsewhere, "the gate is unknown until the host says it is open")

        try await openGate(rig)

        XCTAssertEqual(places(rig)["stall-a"], .current(position: 1, of: 1))
    }
}
