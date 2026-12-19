// NostromoKit — FocusRegionStateHoldTests.swift
//
// An agent's show while he types or a card is current (decision 16, invariant 17): the frontmost pane
// stays, the pane the show named is marked unread. Not holding, `apply` is as it always was.

import XCTest
@testable import NostromoKit

final class FocusRegionStateHoldTests: XCTestCase {

    private let region = FocusRegionState.compactRegion
    private let available = ["repl", "a", "b"]

    private func front(_ state: FocusRegionState, _ path: String? = nil, _ panes: [String]? = nil) -> String {
        state.frontmostPane(for: path ?? region, available: panes ?? available, fallback: "repl")
    }

    private func chatInFront() -> FocusRegionState {
        var state = FocusRegionState()
        state.select(paneId: "repl", regionPath: region, contentVersion: 1)
        return state
    }

    func testAHeldShowLeavesTheFrontmostPaneAndMarksTheNamedPaneUnread() {
        var state = chatInFront()
        state.apply(change: .activeTabOnly(paths: ["root"]), regionPath: region, treeActivePaneId: "a", focusedPane: "b",
                    available: available, holding: true)
        XCTAssertEqual(front(state), "repl")
        XCTAssertTrue(state.isUnread(paneId: "b", regionPath: region, contentVersion: 1))
        XCTAssertFalse(state.isUnread(paneId: "a", regionPath: region, contentVersion: 1),
                       "the focused pane is the one the show named")
    }

    func testAHeldShowThatNamesThePaneThroughTheTreeAloneMarksItUnread() {
        var state = chatInFront()
        state.apply(change: .tabMembership(paths: ["root"]), regionPath: region, treeActivePaneId: "a", focusedPane: nil,
                    available: available, holding: true)
        XCTAssertEqual(front(state), "repl")
        XCTAssertTrue(state.isUnread(paneId: "a", regionPath: region, contentVersion: 1))
    }

    func testNotHoldingTheShowBringsThePaneForwardAsToday() {
        var held = chatInFront()
        var free = chatInFront()
        free.apply(change: .activeTabOnly(paths: ["root"]), regionPath: region, treeActivePaneId: "a", focusedPane: "b", available: available)
        XCTAssertEqual(front(free), "b")
        var explicit = chatInFront()
        explicit.apply(change: .activeTabOnly(paths: ["root"]), regionPath: region, treeActivePaneId: "a", focusedPane: "b",
                       available: available, holding: false)
        XCTAssertEqual(explicit, free)
        held.apply(change: .activeTabOnly(paths: ["root"]), regionPath: region, treeActivePaneId: "a", focusedPane: "b",
                   available: available, holding: true)
        XCTAssertNotEqual(held, free)
    }

    func testAContentOnlyRepublishWhileHoldingChangesNothing() {
        var state = chatInFront()
        let before = state
        state.apply(change: .contentOnly, regionPath: region, treeActivePaneId: "a", focusedPane: nil,
                    available: available, holding: true)
        state.apply(change: .identical, regionPath: region, treeActivePaneId: "a", focusedPane: nil,
                    available: available, holding: true)
        XCTAssertEqual(state, before)
    }

    func testAHeldShowForThePaneAlreadyInFrontMarksNothing() {
        var state = chatInFront()
        let before = state
        state.apply(change: .activeTabOnly(paths: ["root"]), regionPath: region, treeActivePaneId: "repl", focusedPane: "repl",
                    available: available, holding: true)
        XCTAssertEqual(state, before)
    }

    func testAShowForAPaneNotInTheRegionDoesNothingHeldOrNot() {
        var state = chatInFront()
        let before = state
        state.apply(change: .activeTabOnly(paths: ["root"]), regionPath: region, treeActivePaneId: nil, focusedPane: "elsewhere",
                    available: available, holding: true)
        XCTAssertEqual(state, before)
    }

    func testAHeldShowInOneRegionDoesNotMoveAnother() {
        var state = FocusRegionState()
        state.select(paneId: "repl", regionPath: "0", contentVersion: 1)
        state.select(paneId: "c", regionPath: "1", contentVersion: 1)
        let left = ["repl", "a"], right = ["c", "d"]
        for (path, panes) in [("0", left), ("1", right)] {
            state.apply(change: .activeTabOnly(paths: ["root"]), regionPath: path, treeActivePaneId: nil, focusedPane: "d",
                        available: panes, holding: true)
        }
        XCTAssertEqual(front(state, "0", left), "repl")
        XCTAssertEqual(front(state, "1", right), "c")
        XCTAssertTrue(state.isUnread(paneId: "d", regionPath: "1", contentVersion: 1))
        XCTAssertFalse(state.isUnread(paneId: "a", regionPath: "0", contentVersion: 1))
    }

    func testSelectingTheHeldPaneClearsItsMark() {
        var state = chatInFront()
        state.apply(change: .activeTabOnly(paths: ["root"]), regionPath: region, treeActivePaneId: nil, focusedPane: "b",
                    available: available, holding: true)
        state.select(paneId: "b", regionPath: region, contentVersion: 1)
        XCTAssertEqual(front(state), "b")
        XCTAssertFalse(state.isUnread(paneId: "b", regionPath: region, contentVersion: 1))
    }
}
