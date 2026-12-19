// NostromoKit — FocusTabRulesTests.swift
//
// The one focus screen's tab and quiet-reconnect rules (docs/prds/one-focus-screen.md, decisions 7 and
// 16, criteria 17, 18 and 26a): which tab opens, when a show is held, Chat's dot, which status lines
// go to Chat, the quiet reconnect, and the selections that put Chat in front.

import XCTest
@testable import NostromoKit

final class FocusTabRulesTests: XCTestCase {

    // MARK: - FocusOpenTab

    func testOpensOnChatWhenACardIsCurrentAQuestionIsOpenHeCameFromTheQueueOrItIsTheFirstOpen() {
        let available = ["repl", "diff"]
        for card in [false, true] {
            for question in [false, true] {
                for arrival in [FocusArrival.sessionsRow, .queueRow] {
                    for before in [false, true] {
                        let forced = card || question || arrival == .queueRow || !before
                        let tab = FocusOpenTab.initial(cardCurrent: card, questionOpen: question, arrival: arrival,
                                                       openedBefore: before, lastFront: "diff", available: available)
                        XCTAssertEqual(tab, forced ? "repl" : "diff",
                                       "card \(card) question \(question) \(arrival) before \(before)")
                    }
                }
            }
        }
    }

    func testOtherwiseTheTabLastInFrontIfItIsStillThere() {
        XCTAssertEqual(FocusOpenTab.initial(cardCurrent: false, questionOpen: false, arrival: .sessionsRow,
                                            openedBefore: true, lastFront: "diff", available: ["repl", "diff"]), "diff")
        XCTAssertEqual(FocusOpenTab.initial(cardCurrent: false, questionOpen: false, arrival: .sessionsRow,
                                            openedBefore: true, lastFront: "gone", available: ["repl", "diff"]), "repl")
        XCTAssertEqual(FocusOpenTab.initial(cardCurrent: false, questionOpen: false, arrival: .sessionsRow,
                                            openedBefore: true, lastFront: nil, available: ["repl", "diff"]), "repl")
        XCTAssertEqual(FocusOpenTab.initial(cardCurrent: false, questionOpen: false, arrival: .sessionsRow,
                                            openedBefore: true, lastFront: "repl", available: ["repl", "diff"]), "repl")
    }

    // MARK: - FocusHold

    func testAShowIsHeldWhileTheBoxHasFocusOrACardIsCurrent() {
        XCTAssertFalse(FocusHold.holding(composerFocused: false, cardCurrent: false))
        XCTAssertTrue(FocusHold.holding(composerFocused: true, cardCurrent: false))
        XCTAssertTrue(FocusHold.holding(composerFocused: false, cardCurrent: true))
        XCTAssertTrue(FocusHold.holding(composerFocused: true, cardCurrent: true))
    }

    // MARK: - ChatTabDot

    func testTheDotShowsForAnArrivalWhileChatIsHiddenAndClearsWhenChatIsShown() {
        var dot = ChatTabDot()
        XCTAssertFalse(dot.shows)
        dot.arrived(chatShown: true)
        XCTAssertFalse(dot.shows, "an arrival while Chat is shown dots nothing")
        dot.arrived(chatShown: false)
        XCTAssertTrue(dot.shows)
        dot.arrived(chatShown: false)
        XCTAssertTrue(dot.shows)
        dot.chatShown()
        XCTAssertFalse(dot.shows)
        dot.arrived(chatShown: true)
        XCTAssertFalse(dot.shows, "an arrival after the dot cleared, while shown, adds none")
    }

    func testShowingChatWithNoDotChangesNothing() {
        var dot = ChatTabDot()
        dot.chatShown()
        XCTAssertEqual(dot, ChatTabDot())
    }

    // MARK: - FocusHeaderLink

    func testTheStatusLineGoesToChatForAWaitingStallOrAnOpenQuestion() {
        XCTAssertFalse(FocusHeaderLink.goesToChat(waitingStall: false, questionOpen: false))
        XCTAssertTrue(FocusHeaderLink.goesToChat(waitingStall: true, questionOpen: false))
        XCTAssertTrue(FocusHeaderLink.goesToChat(waitingStall: false, questionOpen: true))
        XCTAssertTrue(FocusHeaderLink.goesToChat(waitingStall: true, questionOpen: true))
    }

    // MARK: - QuietReconnect

    func testNotCurrentLinesShowExceptWhileTheLinkComesBackQuietlyFromNoConnection() {
        for notCurrent in [false, true] {
            for noConnection in [false, true] {
                for quiet in [false, true] {
                    let expected = notCurrent && !(noConnection && quiet)
                    XCTAssertEqual(QuietReconnect.showsNotCurrent(notCurrent: notCurrent,
                                                                  reasonIsNoConnection: noConnection, quiet: quiet),
                                   expected, "notCurrent \(notCurrent) noConnection \(noConnection) quiet \(quiet)")
                }
            }
        }
    }

    func testOnlyANotCurrentBoxDuringAQuietReconnectIsSuspendedAndNoRefusedStateGetsABox() {
        let cases: [SendAvailability] = [.ok, .watch, .notAccepted(host: "kobe"), .focusClosed, .noAct, .notCurrent]
        for availability in cases {
            for quiet in [false, true] {
                let footer = QuietReconnect.footer(availability: availability, quiet: quiet)
                switch availability {
                case .ok:         XCTAssertEqual(footer, .box)
                case .notCurrent: XCTAssertEqual(footer, quiet ? .suspendedBox : .notice)
                default:          XCTAssertEqual(footer, .notice, "\(availability) quiet \(quiet)")
                }
            }
        }
    }

    // MARK: - FocusChatShown.selections

    private func leaf(_ id: String) -> PaneTree { .leaf(paneId: id) }

    private func tabs(_ children: [PaneTree], active: Int = 0) -> PaneTree {
        .tabs(children: children, labels: children.map { _ in "x" }, active: active, region: nil)
    }

    /// Applies the selections to a fresh region state the way `DaemonStore.selectPane` does.
    private func applied(_ selections: [FocusChatShown.Selection]) -> FocusRegionState {
        var region = FocusRegionState()
        for selection in selections {
            region.select(paneId: selection.paneId, regionPath: selection.regionPath, contentVersion: 0)
        }
        return region
    }

    func testSelectionsForNoLayoutAreEmpty() {
        XCTAssertEqual(FocusChatShown.selections(plan: nil), [])
    }

    func testSelectionsForASingleStripSelectChatInTheCompactRegion() {
        let plan = layoutPlan(tree: tabs([leaf("repl"), leaf("diff")], active: 1), width: .compact)
        XCTAssertEqual(FocusChatShown.selections(plan: plan),
                       [FocusChatShown.Selection(regionPath: FocusRegionState.compactRegion, paneId: "repl")])
        XCTAssertTrue(FocusChatShown.isShown(plan: plan, region: applied(FocusChatShown.selections(plan: plan))))
    }

    func testSelectionsForRegionsBringChatInFrontThroughEveryTabGroupOnItsPath() {
        // Chat sits in an inner tab group which is itself the second tab of an outer one.
        let tree = tabs([leaf("diff"), tabs([leaf("other"), leaf("repl")])], active: 0)
        let plan = layoutPlan(tree: tree, width: .regular)
        let selections = FocusChatShown.selections(plan: plan)
        XCTAssertEqual(selections.count, 2, "one per tab group on the path")
        XCTAssertEqual(selections.last?.paneId, "repl")
        XCTAssertFalse(FocusChatShown.isShown(plan: plan, region: FocusRegionState()))
        XCTAssertTrue(FocusChatShown.isShown(plan: plan, region: applied(selections)))
    }

    func testSelectionsForRegionsWithChatInASplitSelectOnlyItsOwnGroup() {
        let tree = PaneTree.split(direction: .horizontal, children: [
            tabs([leaf("a"), leaf("b")]), tabs([leaf("diff"), leaf("repl")]),
        ], ratios: [0.5, 0.5])
        let plan = layoutPlan(tree: tree, width: .regular)
        let selections = FocusChatShown.selections(plan: plan)
        XCTAssertEqual(selections.map(\.paneId), ["repl"])
        XCTAssertTrue(FocusChatShown.isShown(plan: plan, region: applied(selections)))
    }

    func testSelectionsFailClosedWhenChatCannotBeResolved() {
        XCTAssertEqual(FocusChatShown.selections(plan: layoutPlan(tree: leaf("diff"), width: .regular)), [])
        let twice = PaneTree.split(direction: .horizontal, children: [leaf("repl"), leaf("repl")], ratios: [0.5, 0.5])
        XCTAssertEqual(FocusChatShown.selections(plan: layoutPlan(tree: twice, width: .regular)), [])
    }
}
