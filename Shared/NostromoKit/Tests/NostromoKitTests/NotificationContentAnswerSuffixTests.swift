// NostromoKit — NotificationContentAnswerSuffixTests.swift
//
// A decision's enriched body used to end " · answer on your Mac" because the phone only read it. Now a
// notification for a decision THIS device may answer (the primary's `may_answer`) carries an "Answer…" button, so
// the line stops saying the phone cannot. What these guard:
//   - a decision this device may answer shows the line alone;
//   - a decision it may not (or the primary did not say) keeps the suffix;
//   - no other kind ever has the suffix, either way;
//   - which pushes get enriched at all is unchanged.

import XCTest
@testable import NostromoKit

final class NotificationContentAnswerSuffixTests: XCTestCase {

    private let contract = NotificationContent(title: "Mother · sendai", body: "Job 3f9a1c2e asked a question")
    private let suffix = " · answer on your Mac"
    private let line = "Which database should the migration use?"

    private func payload(_ kind: PushPayload.Kind, host: String = "sendai", resolved: Bool = false) -> PushPayload {
        PushPayload(item: "item-1", kind: kind, host: host, ref: nil, resolved: resolved)
    }

    private func detail(_ text: String? = nil, mayAnswer: Bool, waiting: Bool = true) -> PushDetailWire {
        PushDetailWire(itemRef: "item-1", waiting: waiting, text: text ?? line, host: "sendai", mayAnswer: mayAnswer)
    }

    private func compose(_ kind: PushPayload.Kind, _ detail: PushDetailWire?, resolved: Bool = false) -> NotificationContent {
        NotificationContentComposer.compose(contract: contract, payload: payload(kind, resolved: resolved), detail: detail)
    }

    // MARK: - The suffix

    func testADecisionThisDeviceMayAnswerShowsTheLineWithoutTheSuffix() {
        let out = compose(.decision, detail(mayAnswer: true))
        XCTAssertEqual(out.body, line)
        XCTAssertFalse(out.body.contains("answer on your Mac"))
        XCTAssertEqual(out.subtitle, "Job 3f9a1c2e asked a question", "the contract body still moves to the subtitle")
        XCTAssertEqual(out.title, "Mother · sendai")
    }

    func testADecisionThisDeviceMayNotAnswerKeepsTheSuffix() {
        let out = compose(.decision, detail(mayAnswer: false))
        XCTAssertEqual(out.body, line + suffix)
        XCTAssertEqual(out.subtitle, "Job 3f9a1c2e asked a question")
    }

    func testADetailThatDoesNotSayWhetherThisDeviceMayAnswerKeepsTheSuffix() throws {
        let data = Data("""
        {"type":"push_detail","item_ref":"item-1","waiting":true,"text":"\(line)","host":"sendai"}
        """.utf8)
        let parsed = try XCTUnwrap(PushDetailWire.parse(data))
        XCTAssertEqual(compose(.decision, parsed).body, line + suffix)
    }

    func testADetailThatSaysThisDeviceMayAnswerDropsTheSuffix() throws {
        let data = Data("""
        {"type":"push_detail","item_ref":"item-1","waiting":true,"text":"\(line)","host":"sendai","may_answer":true}
        """.utf8)
        let parsed = try XCTUnwrap(PushDetailWire.parse(data))
        XCTAssertEqual(compose(.decision, parsed).body, line)
    }

    func testALongDecisionLineIsStillCutAtOneHundredAndFortyCharactersWithOrWithoutTheSuffix() {
        let long = String(repeating: "x", count: 300)
        XCTAssertEqual(compose(.decision, detail(long, mayAnswer: true)).body, String(repeating: "x", count: 140))
        XCTAssertEqual(compose(.decision, detail(long, mayAnswer: false)).body, String(repeating: "x", count: 140) + suffix)
    }

    func testNoOtherKindEverGetsTheSuffixWhateverMayAnswerSays() {
        for kind in [PushPayload.Kind.mother, .review] {
            for mayAnswer in [true, false] {
                let out = compose(kind, detail(mayAnswer: mayAnswer))
                XCTAssertEqual(out.body, line, "\(kind) mayAnswer \(mayAnswer)")
            }
        }
    }

    func testApprovalAndSummaryStayTheContractWhateverMayAnswerSays() {
        for kind in [PushPayload.Kind.approval, .summary] {
            for mayAnswer in [true, false] {
                XCTAssertEqual(compose(kind, detail(mayAnswer: mayAnswer)), contract, "\(kind) mayAnswer \(mayAnswer)")
            }
        }
    }

    func testMayAnswerDoesNotMakeAnythingElseEnrich() {
        // No usable detail, or the item no longer waits, or a replacement: the contract, exactly, even if
        // the device may answer.
        XCTAssertEqual(compose(.decision, nil), contract)
        XCTAssertEqual(compose(.decision, detail(mayAnswer: true, waiting: false)), contract)
        XCTAssertEqual(compose(.decision, detail(mayAnswer: true), resolved: true), contract)
        XCTAssertEqual(compose(.decision, PushDetailWire(itemRef: "item-1", waiting: true, text: nil, host: "sendai",
                                                         mayAnswer: true)), contract)
    }

    func testTheSuffixWordsAreUnchanged() {
        XCTAssertEqual(NotificationContentComposer.decisionSuffix, " · answer on your Mac")
    }

    // MARK: - Which pushes enrich is unchanged

    func testADecisionOnAPersonalHostStillEnrichesAndAWorkHostStillDoesNot() {
        let prefs = EnrichmentPrefs()
        XCTAssertTrue(EnrichmentPolicy.shouldEnrich(payload: payload(.decision, host: "kobe"),
                                                    hostClasses: ["kobe": .personal], prefs: prefs))
        XCTAssertFalse(EnrichmentPolicy.shouldEnrich(payload: payload(.decision, host: "kobe"),
                                                     hostClasses: ["kobe": .work], prefs: prefs))
        XCTAssertFalse(EnrichmentPolicy.shouldEnrich(payload: payload(.decision, host: "kobe"),
                                                     hostClasses: [:], prefs: prefs), "an unknown host counts as work")
    }

    func testAPersonalHostDecisionIsNotEnrichedWhenTheOperatorSwitchedThatHostOff() {
        var prefs = EnrichmentPrefs()
        prefs.set(host: "kobe", enabled: false)
        XCTAssertFalse(EnrichmentPolicy.shouldEnrich(payload: payload(.decision, host: "kobe"),
                                                     hostClasses: ["kobe": .personal], prefs: prefs))
    }

    func testAnApprovalAReplacementAndASummaryAreNeverEnriched() {
        let classes: [String: HostClassWire] = ["kobe": .personal]
        let prefs = EnrichmentPrefs()
        XCTAssertFalse(EnrichmentPolicy.shouldEnrich(payload: payload(.approval, host: "kobe"),
                                                     hostClasses: classes, prefs: prefs))
        XCTAssertFalse(EnrichmentPolicy.shouldEnrich(payload: payload(.decision, host: "kobe", resolved: true),
                                                     hostClasses: classes, prefs: prefs))
        XCTAssertFalse(EnrichmentPolicy.shouldEnrich(payload: payload(.summary, host: "kobe"),
                                                     hostClasses: classes, prefs: prefs))
    }
}
