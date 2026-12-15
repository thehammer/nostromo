// NostromoKit — DenyTargetTests.swift
//
// A tap may GUESS where to navigate; a Deny may not, because it ends in a signed answer. `DenyTarget` takes only
// what the primary said about THIS item:
//   - the named tag, listed by the store: that session;
//   - the named tag, not listed yet: wait (never another session);
//   - an item that ended: how it ended, from `detail.ended`;
//   - no detail, a detail that names no tag, or another item's: refused with a fixed reason;
//   - never the host's "single session with approvals waiting" guess that a tap uses.

import XCTest
@testable import NostromoKit

final class DenyTargetTests: XCTestCase {

    private let host = "kobe"
    private let x = PushPayload(item: "approval-X", kind: .approval, host: "kobe")

    private func session(_ tag: String) -> ApprovalRoute.Session { .init(host: "kobe", tag: tag) }

    private func context(waiting: [String], focuses: [String] = [], connected: Bool = true) -> ApprovalRoute.Context {
        ApprovalRoute.Context(waiting: waiting.map(session), focuses: focuses.map(session), connected: connected,
                              hosts: ["kobe"])
    }

    private func detail(item: String = "approval-X", waiting: Bool = true, tag: String?,
                        ended: PushEndedWire? = nil, host: String? = "kobe") -> PushDetailWire {
        PushDetailWire(itemRef: item, waiting: waiting, text: nil, host: host, tag: tag, ended: ended)
    }

    // MARK: - Two sessions with approvals waiting on one host

    func testTheNamedSessionIsTheTargetWhenTheStoreListsIt() {
        let target = DenyTarget.resolve(payload: x, detail: detail(tag: "cody-1"),
                                        context: context(waiting: ["cody-1", "cody-2"]))
        XCTAssertEqual(target, .session(host: "kobe", tag: "cody-1"))
    }

    func testADenyForXNeverTargetsYWhenXIsNotListedYet() {
        // X lives in cody-1; only cody-2 (Y) is listed. A tap would go to the single listed session.
        let ctx = context(waiting: ["cody-2"])
        XCTAssertEqual(ApprovalRoute.resolve(payload: x, detail: nil, context: ctx), .chat(host: "kobe", tag: "cody-2"),
                       "the tap's guess, which a Deny must never use")
        XCTAssertEqual(DenyTarget.resolve(payload: x, detail: detail(tag: "cody-1"), context: ctx), .awaiting)
    }

    func testADenyWithNoNamedTagNeverFallsBackToTheSingleSessionGuess() {
        let ctx = context(waiting: ["cody-2"])   // exactly one session waits: the tap would open it
        for d in [detail(tag: nil), nil] as [PushDetailWire?] {
            let target = DenyTarget.resolve(payload: x, detail: d, context: ctx)
            XCTAssertEqual(target, .failed(.unresolved), "detail \(String(describing: d))")
            if case .session = target { XCTFail("a guess") }
        }
    }

    func testADenyWithTwoSessionsWaitingAndNoNamedTagRefuses() {
        XCTAssertEqual(DenyTarget.resolve(payload: x, detail: detail(tag: nil),
                                          context: context(waiting: ["cody-1", "cody-2"])), .failed(.unresolved))
    }

    func testAnotherItemsDetailIsNotThisItems() {
        let target = DenyTarget.resolve(payload: x, detail: detail(item: "approval-Y", tag: "cody-2"),
                                        context: context(waiting: ["cody-1", "cody-2"]))
        XCTAssertEqual(target, .failed(.unresolved))
        let otherHost = DenyTarget.resolve(payload: x, detail: detail(tag: "cody-2", host: "other"),
                                           context: context(waiting: ["cody-2"]))
        XCTAssertEqual(otherHost, .failed(.unresolved))
    }

    func testATagThatIsABuiltInOrInvalidIsRefused() {
        XCTAssertEqual(DenyTarget.resolve(payload: x, detail: detail(tag: "../etc"),
                                          context: context(waiting: ["cody-1"])), .failed(.unresolved))
    }

    // MARK: - Ended

    func testAnItemThatEndedShowsHowItEndedNotSomeSessionsCards() {
        let ended = PushEndedWire(how: .answered, byDevice: "Ada's iPad", at: Date())
        let target = DenyTarget.resolve(payload: x, detail: detail(waiting: false, tag: nil, ended: ended),
                                        context: context(waiting: ["cody-2"]))
        XCTAssertEqual(target, .ended(ended))
    }

    func testAnItemThatEndedWithNoWordOnHowIsNothingWaiting() {
        XCTAssertEqual(DenyTarget.resolve(payload: x, detail: detail(waiting: false, tag: nil),
                                          context: context(waiting: ["cody-2"])), .failed(.nothingWaiting))
    }

    func testAStaleNotificationIsNothingWaiting() {
        let stale = PushPayload(item: "approval-X", kind: .approval, host: "kobe", resolved: true)
        XCTAssertEqual(DenyTarget.resolve(payload: stale, detail: nil, context: context(waiting: ["cody-1"])),
                       .failed(.nothingWaiting))
    }

    // MARK: - A failed detail fetch

    func testAFailedDetailFetchRefusesWithAFixedReasonWhenConnectedAndWhenNot() {
        XCTAssertEqual(DenyTarget.resolve(payload: x, detail: nil, context: context(waiting: ["cody-1"])),
                       .failed(.unresolved))
        XCTAssertEqual(DenyTarget.resolve(payload: x, detail: nil, context: context(waiting: ["cody-1"], connected: false)),
                       .failed(.unreachable))
        XCTAssertEqual(DenyCopy.notDenied(.unresolved, host: "kobe"), "Not denied: could not tell which session on kobe is asking")
    }

    func testTheNamedSessionOnAHostTheStoreDoesNotKnowYetWaits() {
        let empty = ApprovalRoute.Context(waiting: [], connected: true)
        XCTAssertEqual(DenyTarget.resolve(payload: x, detail: detail(tag: "cody-1"), context: empty), .awaiting)
    }
}
