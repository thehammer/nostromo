// NostromoKit — ApprovalFeedbackTests.swift
//
// "A haptic only when a card becomes the one to answer, or for this phone's own answer, and only once."
// What these guard (`ApprovalFeedback`):
//   * a card that BECOMES the current one while the app is active earns .arrival, once; a re-render of
//     the same snapshot earns nothing;
//   * a card that arrives while another is current is silent until it becomes current (then it is an
//     arrival); a card already seen (a reconnect, a re-attach) is silent;
//   * nothing is queued for later: when the app is not active before or after, there is no arrival, and
//     coming back to the foreground does not replay one;
//   * this phone's own answer: Allow accepted earns .allowed, Deny accepted earns .denied; refused,
//     answered elsewhere, expired and not sent each earn .refused; each only once;
//   * the Face ID sheet (authenticating, then cancelled), signing and sending alone, and a card
//     withdrawn unanswered earn nothing;
//   * when several things change at once an error wins over a success, and a success over an arrival;
//   * the snapshot cannot carry anything a haptic could leak: only card ids, a flag and the phase of
//     the answers (pinned by reading the source, since a private field cannot be probed from here), and
//     `ChatFeedback` has no field for approvals, stalls or cards.

import XCTest
@testable import NostromoKit

final class ApprovalFeedbackTests: XCTestCase {

    private func snapshot(current: String? = nil, seen: Set<String> = [], active: Bool = true,
                          answers: [String: ApprovalChoiceState] = [:]) -> ApprovalFeedback.Snapshot {
        ApprovalFeedback.Snapshot(currentCardId: current, seenCardIds: seen, appActive: active, answers: answers)
    }

    private func event(_ old: ApprovalFeedback.Snapshot, _ new: ApprovalFeedback.Snapshot) -> ApprovalFeedback.Event? {
        ApprovalFeedback.event(from: old, to: new)
    }

    // MARK: - Arrival

    func testACardThatBecomesTheCurrentOneWhileTheAppIsActiveEarnsAnArrival() {
        XCTAssertEqual(event(snapshot(), snapshot(current: "a")), .arrival)
    }

    func testAnArrivalIsFeltOnceAndNotAgainOnARerender() {
        let arrived = snapshot(current: "a")
        XCTAssertEqual(event(snapshot(), arrived), .arrival)

        XCTAssertNil(event(arrived, arrived), "the same snapshot again")
        XCTAssertNil(event(arrived, snapshot(current: "a")), "an equal snapshot built again")
        // The view marks the card seen once it has been current: still nothing.
        XCTAssertNil(event(arrived, snapshot(current: "a", seen: ["a"])))
        XCTAssertNil(event(snapshot(current: "a", seen: ["a"]), snapshot(current: "a", seen: ["a"])))
    }

    func testACardThatArrivesWhileAnotherIsCurrentIsSilentUntilItBecomesCurrent() {
        // "x" is current and "y" is waiting behind it. The snapshot has no field for a waiting card, so
        // the two snapshots are equal: the current card does not change.
        let onlyX = snapshot(current: "x", seen: ["x"])
        let xWithYWaiting = snapshot(current: "x", seen: ["x"])

        XCTAssertNil(event(onlyX, xWithYWaiting))

        // "x" is gone: "y" becomes current and has not been seen.
        let yCurrent = snapshot(current: "y", seen: ["x"])
        XCTAssertEqual(event(xWithYWaiting, yCurrent), .arrival)
    }

    func testTheNextCardBecomingCurrentAfterThisPhonesAnswerIsAnArrivalOnceTheAnswerIsSettled() {
        let answered = snapshot(current: "x", seen: ["x"], answers: ["x": .answered(.allowOnce)])
        let nextCurrent = snapshot(current: "y", seen: ["x"], answers: ["x": .answered(.allowOnce)])

        XCTAssertEqual(event(answered, nextCurrent), .arrival)
    }

    func testACardAlreadySeenIsSilentWhenItIsCurrentAgain() {
        // A reconnect or a re-attach: the card comes back as current but this view has had it before.
        XCTAssertNil(event(snapshot(), snapshot(current: "a", seen: ["a"])))
        XCTAssertNil(event(snapshot(current: "b", seen: ["a", "b"]), snapshot(current: "a", seen: ["a", "b"])))
    }

    func testACardWithdrawnUnansweredEarnsNothing() {
        XCTAssertNil(event(snapshot(current: "a", seen: ["a"]), snapshot(current: nil, seen: ["a"])))
        XCTAssertNil(event(snapshot(current: "a"), snapshot(current: nil)))
    }

    func testNothingChangingEarnsNothing() {
        XCTAssertNil(event(snapshot(), snapshot()))
        XCTAssertNil(event(snapshot(active: false), snapshot(active: false)))
    }

    // MARK: - The app is not active

    func testNoArrivalWhenTheAppIsNotActiveAfterwards() {
        XCTAssertNil(event(snapshot(active: true), snapshot(current: "a", active: false)))
    }

    func testNoArrivalWhenTheAppWasNotActiveBefore() {
        XCTAssertNil(event(snapshot(active: false), snapshot(current: "a", active: true)))
    }

    func testNoArrivalWhileInTheBackgroundAndNoneIsQueuedForWhenTheAppComesBack() {
        // A card becomes current in the background...
        XCTAssertNil(event(snapshot(active: false), snapshot(current: "a", active: false)))
        // ...the app comes to the foreground with that card current: no tick for something that came earlier.
        XCTAssertNil(event(snapshot(current: "a", active: false), snapshot(current: "a", active: true)))
        // ...and it stays silent afterwards.
        XCTAssertNil(event(snapshot(current: "a", active: true), snapshot(current: "a", active: true)))
    }

    func testAnArrivalWhileActiveStillEarnsItsTickAfterAnEarlierBackgroundSpell() {
        let backgrounded = snapshot(current: "a", seen: ["a"], active: false)
        let foregrounded = snapshot(current: "a", seen: ["a"], active: true)
        XCTAssertNil(event(backgrounded, foregrounded))

        XCTAssertEqual(event(foregrounded, snapshot(current: "b", seen: ["a"], active: true)), .arrival)
    }

    // MARK: - This phone's own answer: success

    func testAnAllowTheHostAcceptedEarnsAllowedOnce() {
        let sent = snapshot(current: "a", seen: ["a"], answers: ["a": .sent(.allowOnce)])
        let accepted = snapshot(current: "a", seen: ["a"], answers: ["a": .answered(.allowOnce)])

        XCTAssertEqual(event(sent, accepted), .allowed)
        XCTAssertNil(event(accepted, accepted), "a re-render of the accepted state")
        XCTAssertNil(event(accepted, snapshot(current: "a", seen: ["a"], answers: ["a": .answered(.allowOnce)])))
    }

    func testADenyTheHostAcceptedEarnsDeniedOnce() {
        let sent = snapshot(current: "a", seen: ["a"], answers: ["a": .sent(.deny)])
        let accepted = snapshot(current: "a", seen: ["a"], answers: ["a": .answered(.deny)])

        XCTAssertEqual(event(sent, accepted), .denied)
        XCTAssertNil(event(accepted, accepted))
    }

    func testAnAnswerAcceptedStraightAfterTheFaceIDSheetEarnsItsOutcomeToo() {
        let authenticating = snapshot(current: "a", seen: ["a"], answers: ["a": .authenticating])

        XCTAssertEqual(event(authenticating, snapshot(current: "a", seen: ["a"], answers: ["a": .answered(.allowOnce)])),
                       .allowed)
    }

    // MARK: - This phone's own answer: failure

    func testAnAnswerTheHostRefusedEarnsRefusedForEachReasonAndForNoReason() {
        let sent = snapshot(current: "a", seen: ["a"], answers: ["a": .sent(.allowOnce)])
        let reasons: [ActRefusalReason?] = [.requestChanged, .timedOut, .approvalsOff, .denyOnly, .notPending,
                                            .clockSkew, nil]

        for reason in reasons {
            let refused = snapshot(current: "a", seen: ["a"], answers: ["a": .refused(reason)])

            XCTAssertEqual(event(sent, refused), .refused, "refused \(String(describing: reason))")
            XCTAssertNil(event(refused, refused), "a re-render of refused \(String(describing: reason))")
        }
    }

    func testADenyTheHostRefusedEarnsRefusedToo() {
        let sent = snapshot(current: "a", seen: ["a"], answers: ["a": .sent(.deny)])

        XCTAssertEqual(event(sent, snapshot(current: "a", seen: ["a"], answers: ["a": .refused(.notPending)])), .refused)
    }

    func testAnAnswerSomeoneElseGotInFirstEarnsRefusedOnce() {
        let sent = snapshot(current: "a", seen: ["a"], answers: ["a": .sent(.allowOnce)])
        let elsewhere = snapshot(current: "a", seen: ["a"], answers: ["a": .answeredElsewhere(by: "Ada's iPhone")])

        XCTAssertEqual(event(sent, elsewhere), .refused)
        XCTAssertNil(event(elsewhere, elsewhere))
    }

    func testAnAnswerThatExpiredBeforeItWasSentEarnsRefusedOnce() {
        let authenticating = snapshot(current: "a", seen: ["a"], answers: ["a": .authenticating])
        let expired = snapshot(current: "a", seen: ["a"], answers: ["a": .expired])

        XCTAssertEqual(event(authenticating, expired), .refused)
        XCTAssertNil(event(expired, expired))
    }

    func testAnAnswerThatCouldNotBeSentEarnsRefusedOnce() {
        let authenticating = snapshot(current: "a", seen: ["a"], answers: ["a": .authenticating])
        let notSent = snapshot(current: "a", seen: ["a"], answers: ["a": .notSent(.noConnection)])

        XCTAssertEqual(event(authenticating, notSent), .refused)
        XCTAssertNil(event(notSent, notSent))
    }

    // MARK: - Things that earn nothing

    func testTheFaceIDSheetAloneEarnsNothingAndNeitherDoesSigningOrSending() {
        let none = snapshot(current: "a", seen: ["a"])
        let authenticating = snapshot(current: "a", seen: ["a"], answers: ["a": .authenticating])
        let sent = snapshot(current: "a", seen: ["a"], answers: ["a": .sent(.allowOnce)])

        XCTAssertNil(event(none, authenticating))
        XCTAssertNil(event(authenticating, sent))
        XCTAssertNil(event(authenticating, authenticating))
        XCTAssertNil(event(sent, sent))
        XCTAssertNil(event(none, sent))
    }

    func testFaceIDCancelledEarnsNothing() {
        let authenticating = snapshot(current: "a", seen: ["a"], answers: ["a": .authenticating])
        let cancelled = snapshot(current: "a", seen: ["a"])

        XCTAssertNil(event(authenticating, cancelled), "the answer went back to nothing: the person cancelled")
    }

    func testAnAnswerThatWasAlreadySettledWhenTheViewAppearedEarnsNothing() {
        // A card kept for its outcome after a re-attach: the view starts with the answer already settled.
        for settled: ApprovalChoiceState in [.answered(.allowOnce), .answered(.deny), .refused(.timedOut),
                                              .answeredElsewhere(by: "Mac"), .expired, .notSent(.noConnection)] {
            let state = snapshot(current: "a", seen: ["a"], answers: ["a": settled])

            XCTAssertNil(event(state, state), "\(settled)")
        }
    }

    // MARK: - Several things at once

    func testAnErrorWinsOverASuccessWhenBothHappenInOneChange() {
        let old = snapshot(current: "a", seen: ["a", "b"],
                           answers: ["a": .sent(.allowOnce), "b": .sent(.allowOnce)])
        let new = snapshot(current: "a", seen: ["a", "b"],
                           answers: ["a": .answered(.allowOnce), "b": .refused(.timedOut)])

        XCTAssertEqual(event(old, new), .refused)
    }

    func testAnErrorWinsOverADenyConfirmationToo() {
        let old = snapshot(answers: ["a": .sent(.deny), "b": .sent(.allowOnce)])
        let new = snapshot(answers: ["a": .answered(.deny), "b": .expired])

        XCTAssertEqual(event(old, new), .refused)
    }

    func testAnAllowedOutcomeWinsOverADeniedOne() {
        let old = snapshot(answers: ["a": .sent(.deny), "b": .sent(.allowOnce)])
        let new = snapshot(answers: ["a": .answered(.deny), "b": .answered(.allowOnce)])

        XCTAssertEqual(event(old, new), .allowed)
    }

    func testAnOutcomeOfThisPhonesAnswerWinsOverTheNextCardsArrival() {
        let old = snapshot(current: "a", seen: ["a"], answers: ["a": .sent(.allowOnce)])
        let new = snapshot(current: "b", seen: ["a"], answers: ["a": .answered(.allowOnce)])

        XCTAssertEqual(event(old, new), .allowed, "one haptic for one change; the tick of the next card is not stacked on it")
    }

    func testAnErrorOnOneCardIsStillFeltWhileAnotherIsUnderWay() {
        let old = snapshot(answers: ["a": .sent(.allowOnce), "b": .authenticating])
        let new = snapshot(answers: ["a": .refused(.notPending), "b": .authenticating])

        XCTAssertEqual(event(old, new), .refused)
    }
}

// MARK: - What the snapshots can hold (read from the source)

final class ApprovalFeedbackSourceTests: XCTestCase {

    /// `<package>/Sources/NostromoKit/<relative>`, found from this file's path
    /// (`<package>/Tests/NostromoKitTests/ApprovalFeedbackTests.swift`).
    private func source(_ relative: String) throws -> String {
        var url = URL(fileURLWithPath: "\(#filePath)")
        for _ in 0..<3 { url.deleteLastPathComponent() }
        url.appendPathComponent("Sources/NostromoKit/\(relative)")
        XCTAssertTrue(FileManager.default.fileExists(atPath: url.path), "source not found at \(url.path)")
        return try String(contentsOf: url, encoding: .utf8)
    }

    /// The code of the file, comments dropped.
    private func code(_ text: String) -> [String] {
        text.components(separatedBy: "\n").compactMap { line in
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            if trimmed.hasPrefix("//") || trimmed.isEmpty { return nil }
            if let range = line.range(of: " //") { return String(line[..<range.lowerBound]) }
            return line
        }
    }

    private struct Declaration {
        let line: String
        let name: String
        let type: String?
        let isComputed: Bool
    }

    /// Every `let`/`var` declaration that starts a line, with its name and written type.
    private func declarations(_ lines: [String]) throws -> [Declaration] {
        let pattern = try NSRegularExpression(
            pattern: #"^\s*(?:(?:public|private|fileprivate|internal|static|lazy|final)(?:\(set\))?\s+)*(?:let|var)\s+(\w+)\s*(?::\s*([^={]+?))?\s*(=.*|\{.*)?$"#)
        return lines.compactMap { line in
            let whole = NSRange(line.startIndex..., in: line)
            guard let match = pattern.firstMatch(in: line, range: whole) else { return nil }
            func group(_ i: Int) -> String? {
                Range(match.range(at: i), in: line).map { String(line[$0]) }
            }
            let tail = group(3) ?? ""
            return Declaration(line: line, name: group(1) ?? "", type: group(2)?.trimmingCharacters(in: .whitespaces),
                               isComputed: tail.hasPrefix("{"))
        }
    }

    func testTheApprovalSnapshotHoldsOnlyCardIdsFlagsAndTheirAnswersPhase() throws {
        let lines = code(try source("UI/ApprovalFeedback.swift"))
        let stored = try declarations(lines).filter { !$0.isComputed && $0.type != nil }
        let allowed: Set<String> = ["String?", "Optional<String>", "Set<String>", "Bool", "[String: Phase]"]

        XCTAssertFalse(stored.isEmpty, "the scan found the snapshot's fields")
        for property in stored {
            XCTAssertTrue(allowed.contains(property.type ?? ""),
                          "stored property `\(property.name): \(property.type ?? "")` is not an id, a flag or a phase")
            XCTAssertTrue(property.line.contains("private"),
                          "stored property `\(property.name)` is not private: a snapshot is read only through `event`")
        }
    }

    func testTheApprovalSnapshotHasNoFieldForTextToolTargetOrHost() throws {
        let lines = code(try source("UI/ApprovalFeedback.swift"))
        let names = try declarations(lines).map { $0.name.lowercased() }
        let forbidden = ["tool", "target", "text", "host", "command", "digest", "preview", "display"]

        XCTAssertFalse(names.isEmpty)
        for name in names {
            for word in forbidden {
                XCTAssertFalse(name.contains(word), "`\(name)` would let a haptic depend on `\(word)`")
            }
        }
    }

    func testTheApprovalEventsAndPhasesCarryNothing() throws {
        let lines = code(try source("UI/ApprovalFeedback.swift"))
        let withPayload = try NSRegularExpression(pattern: #"^\s*case\s+\w+\s*\("#)

        for line in lines {
            let whole = NSRange(line.startIndex..., in: line)
            XCTAssertNil(withPayload.firstMatch(in: line, range: whole), "a case with a payload: \(line)")
        }
    }

    func testTheChatFeedbackSnapshotHasNoFieldForApprovalsStallsOrCards() throws {
        let lines = code(try source("UI/ChatFeedback.swift"))
        let names = try declarations(lines).map { $0.name.lowercased() }

        XCTAssertFalse(names.isEmpty, "the scan found the snapshot's fields")
        for name in names {
            for word in ["approval", "stall", "card"] {
                XCTAssertFalse(name.contains(word), "`\(name)` would let an arrival buzz as a sent message")
            }
        }
    }
}
