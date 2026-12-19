// NostromoKit — FocusScreenRulesTests.swift
//
// The pure rules of the one focus screen (docs/prds/one-focus-screen.md, slice S1b): where a tap goes,
// whether Chat is the tab he sees, the area the approval card is handed while it is not, the PR line,
// and the tab words. No screen size, no clock: fixed literals only.

import XCTest
import CoreGraphics
@testable import NostromoKit

final class FocusScreenRulesTests: XCTestCase {

    // MARK: - Fixtures

    private func leaf(_ id: String) -> PaneTree { .leaf(paneId: id) }

    private func split(_ children: [PaneTree]) -> PaneTree {
        .split(direction: .horizontal, children: children,
               ratios: children.map { _ in 1.0 / Double(children.count) })
    }

    private func tabs(_ children: [PaneTree], _ labels: [String] = [], active: Int = 0) -> PaneTree {
        .tabs(children: children, labels: labels, active: active, region: nil)
    }

    private func plan(_ tree: PaneTree, _ width: WidthClass) -> LayoutPlan {
        layoutPlan(tree: tree, width: width)
    }

    // MARK: - FocusEntry

    func testAPairedMachineFocusOpensTheFocusScreen() {
        XCTAssertEqual(FocusEntry.destination(hostIsPairedMachine: true, egress: nil, tag: "ticket-1",
                                              agentName: "cody"), .focusScreen)
    }

    func testABuiltInNeverOpensOnAnyHost() {
        for tag in ["mother", "perri", "fred", "teri", "huey", "teri-picks"] {
            XCTAssertEqual(FocusEntry.destination(hostIsPairedMachine: true, egress: nil, tag: tag,
                                                  agentName: "cody"), .none, tag)
            XCTAssertEqual(FocusEntry.destination(hostIsPairedMachine: false, egress: .personal, tag: tag,
                                                  agentName: "cody"), .none, tag)
            XCTAssertEqual(FocusEntry.destination(hostIsPairedMachine: false, egress: .work, tag: tag,
                                                  agentName: "cody"), .none, tag)
        }
        XCTAssertEqual(FocusEntry.destination(hostIsPairedMachine: true, egress: nil, tag: "x",
                                              agentName: "plugin:Perri"), .none)
    }

    func testAPersonalMacOpensTheFocusScreen() {
        XCTAssertEqual(FocusEntry.destination(hostIsPairedMachine: false, egress: .personal, tag: "t",
                                              agentName: "cody"), .focusScreen)
    }

    func testAWorkOrUnknownEgressHostOpensTheSheet() {
        XCTAssertEqual(FocusEntry.destination(hostIsPairedMachine: false, egress: .work, tag: "t",
                                              agentName: "cody"), .workSheet)
        XCTAssertEqual(FocusEntry.destination(hostIsPairedMachine: false, egress: nil, tag: "t",
                                              agentName: "cody"), .workSheet)
    }

    // MARK: - FocusChatShown

    func testNoPlanMeansChatIsShown() {
        XCTAssertTrue(FocusChatShown.isShown(plan: nil, region: FocusRegionState()))
    }

    func testASingleEntryMeansChatIsShown() {
        XCTAssertTrue(FocusChatShown.isShown(plan: plan(leaf("repl"), .compact), region: FocusRegionState()))
    }

    func testCompactStripWithReplFrontIsShownAndWithAPaneFrontIsNot() {
        let p = plan(tabs([leaf("repl"), leaf("diff")]), .compact)
        var region = FocusRegionState()
        region.select(paneId: "repl", regionPath: FocusRegionState.compactRegion, contentVersion: 0)
        XCTAssertTrue(FocusChatShown.isShown(plan: p, region: region))
        region.select(paneId: "diff", regionPath: FocusRegionState.compactRegion, contentVersion: 0)
        XCTAssertFalse(FocusChatShown.isShown(plan: p, region: region))
    }

    func testARegionStateThatNeverSelectedAnythingFallsBackToChat() {
        let p = plan(tabs([leaf("repl"), leaf("diff")]), .compact)
        XCTAssertTrue(FocusChatShown.isShown(plan: p, region: FocusRegionState()))
    }

    func testRegularRegionsWhereReplsRegionHasReplFrontIsShown() {
        let p = plan(split([tabs([leaf("repl"), leaf("notes")]), leaf("diff")]), .regular)
        XCTAssertTrue(FocusChatShown.isShown(plan: p, region: FocusRegionState()))
    }

    func testRegularRegionsWhereReplsRegionHasAnotherPaneFrontIsNotShown() {
        let tree = split([tabs([leaf("repl"), leaf("notes")]), leaf("diff")])
        let p = plan(tree, .regular)
        guard let membership = p.regions.first(where: { $0.paneIds.contains("repl") }) else {
            return XCTFail("repl is in a region")
        }
        var region = FocusRegionState()
        region.select(paneId: "notes", regionPath: membership.path, contentVersion: 0)
        XCTAssertFalse(FocusChatShown.isShown(plan: p, region: region))
    }

    func testReplFrontInOneRegionIsShownWhileAnotherRegionSelectsAPane() {
        let tree = split([tabs([leaf("repl"), leaf("notes")]), tabs([leaf("diff"), leaf("code")])])
        let p = plan(tree, .regular)
        let other = p.regions.first { !$0.paneIds.contains("repl") }
        var region = FocusRegionState()
        region.select(paneId: "code", regionPath: other?.path ?? "", contentVersion: 0)
        XCTAssertTrue(FocusChatShown.isShown(plan: p, region: region))
    }

    func testReplInNoRegionFailsClosed() {
        let p = plan(split([leaf("a"), leaf("b")]), .regular)
        XCTAssertFalse(FocusChatShown.isShown(plan: p, region: FocusRegionState()))
    }

    // MARK: - FocusChatShown: nested tab groups (every tab group on the path must have the tab in front)

    private func front(_ paneId: String, in path: String, _ region: inout FocusRegionState) {
        region.select(paneId: paneId, regionPath: path, contentVersion: 0)
    }

    // (a) a region with two tabs: a nested split (its tab is named by its first leaf, "a") and "repl".
    private var nestedTabBesideRepl: PaneTree { tabs([split([leaf("a"), leaf("b")]), leaf("repl")]) }

    func testANestedTabInFrontMeansChatIsNotShownEvenThoughReplIsInTheFlatList() {
        let p = plan(nestedTabBesideRepl, .regular)
        var region = FocusRegionState()
        front("a", in: RegionPath.root, &region)
        XCTAssertFalse(FocusChatShown.isShown(plan: p, region: region))
        // Nothing selected: the drawing shows the first tab, the nested one.
        XCTAssertFalse(FocusChatShown.isShown(plan: p, region: FocusRegionState()))
    }

    func testReplTabInFrontBesideANestedTabIsShown() {
        var region = FocusRegionState()
        front("repl", in: RegionPath.root, &region)
        XCTAssertTrue(FocusChatShown.isShown(plan: plan(nestedTabBesideRepl, .regular), region: region))
    }

    // (b) "repl" inside a nested split under an OUTER tab ("repl" names that tab: its first leaf).
    private var replInsideNestedSplit: PaneTree { tabs([split([leaf("repl"), leaf("x")]), leaf("y")]) }

    func testReplInsideANestedSplitIsNotShownWhileTheOuterTabIsNotInFront() {
        let p = plan(replInsideNestedSplit, .regular)
        var region = FocusRegionState()
        front("y", in: RegionPath.root, &region)
        XCTAssertFalse(FocusChatShown.isShown(plan: p, region: region))
    }

    func testReplInsideANestedSplitIsShownWhileItsOuterTabIsInFront() {
        let p = plan(replInsideNestedSplit, .regular)
        XCTAssertTrue(FocusChatShown.isShown(plan: p, region: FocusRegionState()))
        var region = FocusRegionState()
        front("repl", in: RegionPath.root, &region)
        XCTAssertTrue(FocusChatShown.isShown(plan: p, region: region))
    }

    // Deeper: outer tabs [ inner tabs [ split[p, q], split[repl, r] ], z ].
    private var deeplyNested: PaneTree {
        tabs([tabs([split([leaf("p"), leaf("q")]), split([leaf("repl"), leaf("r")])]), leaf("z")])
    }

    func testDeepNestingNeedsEveryGroupOnThePathInFront() {
        let p = plan(deeplyNested, .regular)
        let inner = RegionPath.tabChild(RegionPath.root, 0)
        var region = FocusRegionState()
        XCTAssertFalse(FocusChatShown.isShown(plan: p, region: region), "inner group shows its first tab")
        front("repl", in: inner, &region)
        XCTAssertTrue(FocusChatShown.isShown(plan: p, region: region), "both groups select the way to repl")
        front("z", in: RegionPath.root, &region)
        XCTAssertFalse(FocusChatShown.isShown(plan: p, region: region), "the outer group is elsewhere")
        front("p", in: RegionPath.root, &region)
        front("q", in: inner, &region)
        XCTAssertFalse(FocusChatShown.isShown(plan: p, region: region), "the inner selection names no tab")
    }

    func testReplAbsentFromANestedLayoutFailsClosed() {
        let p = plan(tabs([split([leaf("a"), leaf("b")]), leaf("c")]), .regular)
        XCTAssertFalse(FocusChatShown.isShown(plan: p, region: FocusRegionState()))
        XCTAssertFalse(FocusChatShown.isShown(plan: plan(leaf("a"), .regular), region: FocusRegionState()))
    }

    func testReplTwiceFailsClosed() {
        let p = plan(tabs([leaf("repl"), split([leaf("repl"), leaf("a")])]), .regular)
        XCTAssertFalse(FocusChatShown.isShown(plan: p, region: FocusRegionState()))
    }

    func testASelectionNamingNoTabIsResolvedAsTheDrawingResolvesIt() {
        var region = FocusRegionState()
        front("ghost", in: RegionPath.root, &region)
        // The drawing falls back to the first tab, so Chat is in front only when the first tab holds it.
        XCTAssertTrue(FocusChatShown.isShown(plan: plan(tabs([leaf("repl"), leaf("a")]), .regular), region: region))
        XCTAssertFalse(FocusChatShown.isShown(plan: plan(nestedTabBesideRepl, .regular), region: region))
    }

    func testASingleReplLeafAtRegularWidthAndAnEmptyStripAreShown() {
        XCTAssertTrue(FocusChatShown.isShown(plan: plan(leaf("repl"), .regular), region: FocusRegionState()))
        XCTAssertTrue(FocusChatShown.isShown(plan: .singleRegion([]), region: FocusRegionState()))
    }

    func testTheCompactStripStillFlattensNestedTabs() {
        let p = plan(replInsideNestedSplit, .compact)
        var region = FocusRegionState()
        front("y", in: FocusRegionState.compactRegion, &region)
        XCTAssertFalse(FocusChatShown.isShown(plan: p, region: region))
        front("repl", in: FocusRegionState.compactRegion, &region)
        XCTAssertTrue(FocusChatShown.isShown(plan: p, region: region))
    }

    // MARK: - FocusCardArea

    private let areas: [CGRect] = [
        .null, .zero, CGRect(x: 0, y: 0, width: 0, height: 100),
        CGRect(x: 0, y: 100, width: 400, height: 600), CGRect(x: -10, y: -10, width: 50, height: 50),
    ]

    func testWhileChatIsShownTheAreaPassesThroughUnchanged() {
        for area in areas {
            let out = FocusCardArea.area(area, chatShown: true)
            XCTAssertEqual(out.isNull, area.isNull)
            if !area.isNull { XCTAssertEqual(out, area) }
        }
    }

    func testWhileChatIsHiddenTheAreaIsEmpty() {
        for area in areas { XCTAssertEqual(FocusCardArea.area(area, chatShown: false), .zero) }
    }

    func testAHiddenChatMakesEveryEndMarkerNotVisibleAndAShownOneKeepsTheExistingRule() {
        let real = CGRect(x: 0, y: 100, width: 400, height: 600)
        let textBox = CGRect(x: 0, y: 150, width: 400, height: 300)
        for markerY in stride(from: CGFloat(-50), through: 900, by: 50) {
            let marker = CGRect(x: 0, y: markerY, width: 400, height: 0)
            XCTAssertFalse(ApprovalEndVisibility.endIsVisible(
                marker: marker, textBox: textBox,
                visibleArea: FocusCardArea.area(real, chatShown: false)), "marker \(markerY)")
            XCTAssertEqual(
                ApprovalEndVisibility.endIsVisible(marker: marker, textBox: textBox,
                                                   visibleArea: FocusCardArea.area(real, chatShown: true)),
                ApprovalEndVisibility.endIsVisible(marker: marker, textBox: textBox, visibleArea: real),
                "marker \(markerY)")
        }
    }

    func testACoverAndAHiddenChatTogetherStillGiveAnEmptyArea() {
        let covered = ApprovalEndVisibility.cardArea(chat: CGRect(x: 0, y: 0, width: 400, height: 600),
                                                     latestButtonShown: false, coverUp: true)
        XCTAssertEqual(FocusCardArea.area(covered, chatShown: false), .zero)
        XCTAssertEqual(FocusCardArea.area(covered, chatShown: true), .zero)
    }

    // MARK: - FocusCardArea.transition (what a change of area means for the read gate)

    private let emptyAreas: [(String, CGRect)] = [
        ("null", .null), ("infinite", .infinite), ("zero", .zero),
        ("zero width", CGRect(x: 0, y: 0, width: 0, height: 100)),
        ("zero height", CGRect(x: 10, y: 10, width: 400, height: 0)),
    ]
    private let shownAreas: [(String, CGRect)] = [
        ("chat", CGRect(x: 0, y: 100, width: 400, height: 600)),
        ("offset chat", CGRect(x: -10, y: -10, width: 50, height: 50)),
    ]

    func testChatComingBackFromAnyEmptyAreaRestartsTheTapGuard() {
        for (e, empty) in emptyAreas {
            for (s, shown) in shownAreas {
                XCTAssertEqual(FocusCardArea.transition(from: empty, to: shown), .chatCameBack, "\(e) -> \(s)")
            }
        }
    }

    func testChatGoingToAnyEmptyAreaInterruptsTheGate() {
        for (s, shown) in shownAreas {
            for (e, empty) in emptyAreas {
                XCTAssertEqual(FocusCardArea.transition(from: shown, to: empty), .interrupted, "\(s) -> \(e)")
            }
        }
    }

    func testAChangeBetweenTwoShownAreasMeansNothingToTheGate() {
        for (a, from) in shownAreas {
            for (b, to) in shownAreas {
                XCTAssertEqual(FocusCardArea.transition(from: from, to: to), FocusCardArea.Transition.none, "\(a) -> \(b)")
            }
        }
        XCTAssertEqual(FocusCardArea.transition(from: CGRect(x: 0, y: 0, width: 400, height: 600),
                                                to: CGRect(x: 0, y: 0, width: 400, height: 300)), FocusCardArea.Transition.none,
                       "a smaller but still visible area (keyboard up) is not an interruption")
    }

    func testAChangeBetweenTwoEmptyAreasMeansNothingToTheGate() {
        for (a, from) in emptyAreas {
            for (b, to) in emptyAreas {
                XCTAssertEqual(FocusCardArea.transition(from: from, to: to), FocusCardArea.Transition.none, "\(a) -> \(b)")
            }
        }
    }

    func testAHiddenChatAreaFromTheRulesCountsAsEmptyForTheTransition() {
        let real = CGRect(x: 0, y: 100, width: 400, height: 600)
        XCTAssertEqual(FocusCardArea.transition(from: FocusCardArea.area(real, chatShown: true),
                                                to: FocusCardArea.area(real, chatShown: false)), .interrupted)
        XCTAssertEqual(FocusCardArea.transition(from: FocusCardArea.area(real, chatShown: false),
                                                to: FocusCardArea.area(real, chatShown: true)), .chatCameBack)
    }

    // MARK: - FocusPRLine

    func testNoNumberMeansNoPRLine() {
        XCTAssertNil(FocusPRLine.text(repo: "Carefeed/admin-portal", number: nil, held: false))
        XCTAssertNil(FocusPRLine.text(repo: nil, number: nil, held: false))
        XCTAssertNil(FocusPRLine.text(repo: nil, number: nil, held: true))
    }

    func testANumberGivesTheLabelWhileTheConversationIsLive() {
        XCTAssertEqual(FocusPRLine.text(repo: "Carefeed/admin-portal", number: 42, held: false),
                       FocusPRLabel.secondary(repo: "Carefeed/admin-portal", number: 42, fallback: nil))
        XCTAssertNotEqual(FocusPRLine.text(repo: "Carefeed/admin-portal", number: 42, held: false), FocusPRLabel.noPR)
    }

    func testAHeldOrStaysOnItsMacFocusShowsNoPRLineEvenWithAPR() {
        XCTAssertNil(FocusPRLine.text(repo: "Carefeed/admin-portal", number: 42, held: true))
    }

    // MARK: - The tab words

    func testEveryContentKindMapsToItsWord() throws {
        let payload = try DescribedFixtures.payload(named: "json_snapshot_object.json")
        let cases: [(PaneContentWire, String)] = [
            (.prList([]), "Queue"),
            (.diff(DiffPayload(repo: "r", number: nil, files: [])), "Diff"),
            (.code(CodePayload(path: "p", revision: "working", firstLine: 1, text: "")), "File"),
            (.ticket(TicketPayload(provider: "jira", key: "K-1", summary: "", status: "", assignee: nil,
                                   url: "", sections: [], comments: [])), "Ticket"),
            (.prConversation(PrConversationPayload(repo: "r", number: nil, title: "", author: "", url: "",
                                                   body: [], threads: [], conversationError: nil)),
             "PR comments"),
            (.describedInterface(payload, value: "x"), "Interface"),
            (.terminal(TerminalPlaceholder(terminalId: "t", label: "l", environment: nil)), "Terminal"),
            (.text("hi"), "Pane"),
            (.jsonSnapshot(["k": "v"]), "Pane"),
            (.loading, "Pane"),
            (.error("boom"), "Pane"),
            (.document(DocumentPayload(title: "d")), "Pane"),
            (.unknown("???"), "Pane"),
        ]
        for (content, word) in cases {
            XCTAssertEqual(TabPlan.fallbackLabel(paneId: "x", content: content), word)
        }
        XCTAssertEqual(TabPlan.fallbackLabel(paneId: "x", content: nil), "Pane")
    }

    func testReplIsChatWithAnyContentAndNothingIsViewReplOrConversation() {
        for content in [nil, PaneContentWire.text("hi"), .loading] {
            XCTAssertEqual(TabPlan.fallbackLabel(paneId: "repl", content: content), "Chat")
        }
        let banned: Set<String> = ["View", "Repl", "Conversation"]
        for content in [nil, PaneContentWire.text("hi"), .loading, .prList([]), .error("e")] {
            XCTAssertFalse(banned.contains(TabPlan.fallbackLabel(paneId: "x", content: content)))
        }
    }

    func testATreeThatLabelsTheReplPaneReplStillYieldsChat() {
        let tree = tabs([leaf("repl"), leaf("notes")], ["Repl", "Notes"])
        XCTAssertEqual(TabPlan.build(tree: tree, content: [:]).first?.label, "Chat")
        XCTAssertEqual(TabPlan.build(tree: tree, content: [:]).last?.label, "Notes")
        guard case .regions(let node) = layoutPlan(tree: split([tree, leaf("diff")]), width: .regular) else {
            return XCTFail("regular width with a split is regions")
        }
        var labels: [String: String] = [:]
        func walk(_ n: RegionNode) {
            switch n {
            case .split(_, let children, _): children.forEach(walk)
            case .tabbed(_, let tabs): tabs.forEach { labels[$0.entry.paneId] = $0.entry.label; walk($0.content) }
            case .bare: break
            }
        }
        walk(node)
        XCTAssertEqual(labels["repl"], "Chat")
        XCTAssertEqual(labels["notes"], "Notes")
    }
}
