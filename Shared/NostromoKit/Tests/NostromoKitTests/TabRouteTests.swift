// NostromoKit — TabRouteTests.swift
//
// Where a navigation lands: a tab's root, or a session's chat. A session's chat is only ever pushed
// onto the Sessions tab's own stack, so an approval (a notification tap or a link) can never open a
// chat on the Queue tab's stack. The Queue tab is where Mother jobs live, not sessions.
//
//   - an approval that names a session: that session's chat, on the Sessions tab;
//   - an approval that names no one session (several waiting, or none): the Sessions tab's list,
//     where the waiting sessions are, never the Queue tab;
//   - the waiting list and a banner land on a tab's root;
//   - the Send screen's chat is a session chat too.

import XCTest
@testable import NostromoKit

final class TabRouteTests: XCTestCase {

    private let homes: [TabBadges.Home] = [.sessions, .queue, .perri]

    // MARK: - An approval route

    func testAnApprovalThatNamesASessionOpensThatSessionsChatOnTheSessionsTab() {
        let route = TabRoute.approval(.chat(host: "studio", tag: "cody-1a2b3c"))
        XCTAssertEqual(route, .sessionChat(host: "studio", tag: "cody-1a2b3c"))
        XCTAssertEqual(route?.tab, .sessions)
    }

    func testAnApprovalThatNamesNoOneSessionOpensTheSessionsListNeverTheQueue() {
        let route = TabRoute.approval(.queue)
        XCTAssertEqual(route, .root(.sessions))
        XCTAssertNotEqual(route, .root(.queue))
        XCTAssertEqual(route?.tab, .sessions)
    }

    func testAnApprovalThatIsUnavailableOpensNothing() {
        XCTAssertNil(TabRoute.approval(.unavailable))
    }

    func testNoApprovalRouteEverLandsOnAnotherTabThanSessions() {
        let routes: [ApprovalRoute] = [.chat(host: "studio", tag: "cody-1a2b3c"), .queue, .unavailable]
        for approval in routes {
            if let route = TabRoute.approval(approval) {
                XCTAssertEqual(route.tab, .sessions, "\(approval) -> \(route)")
            }
        }
    }

    // MARK: - The waiting list

    func testTheWaitingListOpensTheRootOfTheTabThatHoldsTheFirstWaitingItem() {
        for home in homes {
            XCTAssertEqual(TabRoute.waitingList(firstHome: home), .root(home), "\(home)")
        }
    }

    func testTheWaitingListWithNothingWaitingOpensTheQueueRoot() {
        XCTAssertEqual(TabRoute.waitingList(firstHome: nil), .root(.queue))
    }

    // MARK: - A banner

    func testABannerOpensTheRootOfItsHomeTab() {
        for home in homes {
            XCTAssertEqual(TabRoute.banner(home: home), .root(home), "\(home)")
        }
    }

    // MARK: - A session chat and its tab

    func testASessionChatBelongsToTheSessionsTab() {
        XCTAssertEqual(TabRoute.sessionChat(host: "studio", tag: "cody-1a2b3c").tab, .sessions)
    }

    func testARootBelongsToItsOwnTab() {
        for home in homes {
            XCTAssertEqual(TabRoute.root(home).tab, home, "\(home)")
        }
    }

    func testTheSendScreensChatOpensOnTheSessionsTab() {
        let route = TabRoute.sendScreenChat(host: "studio", tag: "cody-1a2b3c")
        XCTAssertEqual(route, .sessionChat(host: "studio", tag: "cody-1a2b3c"))
        XCTAssertEqual(route.tab, .sessions)
    }

    // MARK: - End to end: a notification tap through the Kit

    private let item = "0123456789abcdef"
    private let mine = "cody-1a2b3c"

    private func personal(_ name: String) -> HostEntry {
        HostEntry(name: name, egress: .personal, isPrimary: false, connected: true)
    }

    private func focus(_ tag: String) -> FocusMeta {
        FocusMeta(tag: tag, displayName: "Cody", agentName: "cody", projectName: nil, org: nil,
                  isBuiltIn: false, sessionSummary: nil)
    }

    private func tap(detailTag: String?, _ ctx: ApprovalRoute.Context) -> ApprovalRoute {
        let payload = PushPayload(item: item, kind: .approval, host: "studio", ref: nil, resolved: false)
        let detail = PushDetailWire(itemRef: item, waiting: true, text: nil, host: "studio", tag: detailTag)
        return ApprovalRoute.resolve(payload: payload, detail: detail, context: ctx)
    }

    func testATapThatNamesAListedSessionOpensItsChatOnTheSessionsTab() {
        let ctx = ApprovalRoute.Context.make(hosts: [personal("studio")], approvalRows: [],
                                             hostedFocuses: ["studio": [focus(mine)]], connected: true)
        let route = TabRoute.approval(tap(detailTag: mine, ctx))
        XCTAssertEqual(route, .sessionChat(host: "studio", tag: mine))
        XCTAssertEqual(route?.tab, .sessions)
    }

    func testATapWithTwoSessionsWaitingOnTheHostOpensTheSessionsListNotTheQueue() {
        let rows: [(host: String?, tag: String)] = [(host: "studio", tag: "cody-aaaaaa"),
                                                    (host: "studio", tag: "cody-bbbbbb")]
        let ctx = ApprovalRoute.Context.make(hosts: [personal("studio")], approvalRows: rows,
                                             hostedFocuses: ["studio": [focus("cody-aaaaaa"), focus("cody-bbbbbb")]],
                                             connected: true)
        let route = TabRoute.approval(tap(detailTag: nil, ctx))
        XCTAssertEqual(route, .root(.sessions))
        XCTAssertEqual(route?.tab, .sessions)
    }
}
