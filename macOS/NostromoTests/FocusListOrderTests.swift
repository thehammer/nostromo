import XCTest
import NostromoKit

// The saved, per-Mac order of the sidebar's "By Repo" list (FocusListOrder.swift): how it is seeded and kept
// in step with the focuses that exist, and what each move does. Pure: no views, no defaults.

/// Two orgs, every built-in, no-repo focuses (one with no codebase), repos with one focus and with several,
/// and two same-agent look-alikes. Today's order is alphabetical repos, then agent tag, then id.
enum FocusListFixtures {

    static let carefeed = "Carefeed"
    static let personal = "Personal"

    static func focus(_ id: String, _ agent: String, _ repo: String?, org: String = carefeed) -> Focus {
        Focus(id: id, agentTag: agent, projectPath: repo.map { "/tmp/focus-list-nonexistent/\($0)" },
              isBuiltIn: false, org: org)
    }

    static var all: [Focus] {
        Focus.builtIns + [
            focus("np-b", "beta", nil),
            focus("np-a", "alpha", nil),
            focus("ap-2", "cody", "admin-portal"),
            focus("ap-1", "cody", "admin-portal"),
            focus("ap-3", "claudia", "admin-portal"),
            focus("no-1", "redd", "nostromo"),
            focus("zed-1", "cody", "zed"),
            focus("zed-2", "dora", "zed"),
            focus("blog-1", "cody", "blog", org: personal),
            focus("blog-2", "dora", "blog", org: personal),
            focus("side-1", "cody", "side-project", org: personal),
            Focus(id: "nc-1", agentTag: "writer", projectPath: nil, isBuiltIn: false, noCodebase: true),
        ]
    }

    static let adminPortal = FocusListOrder.sectionKey(org: carefeed, repo: "Admin Portal")
    static let carefeedNoRepo = FocusListOrder.sectionKey(org: carefeed)

    static var seeded: FocusListOrder { FocusListOrder.reconcile(.empty, with: all) }

    /// The rows as short strings, top to bottom: "org:X", "repo:Y", or a focus id.
    static func sequence(_ rows: [NavRow]) -> [String] {
        rows.map { row in
            switch row {
            case .orgHeader(let title): return "org:\(title)"
            case .repoHeader(let name): return "repo:\(name)"
            case .focus(let focus, _, _, _): return focus.id
            }
        }
    }
}

final class FocusListOrderReconcileTests: XCTestCase {

    private typealias F = FocusListFixtures

    func testASectionKeyNamesTheOrgAndTheRepo() {
        XCTAssertEqual(FocusListOrder.sectionKey(org: "Carefeed"), "Carefeed\u{1F}")
        XCTAssertEqual(FocusListOrder.sectionKey(org: "Carefeed", repo: "Admin Portal"), "Carefeed\u{1F}Admin Portal")
    }

    func testWithNothingSavedTheOrderIsSeededFromTodaysSort() {
        let order = F.seeded

        XCTAssertEqual(order.repoGroups[F.carefeed], ["Admin Portal", "Nostromo", "Zed"])
        XCTAssertEqual(order.repoGroups[F.personal], ["Blog", "Side Project"])
        XCTAssertEqual(order.members[F.adminPortal], ["ap-3", "ap-1", "ap-2"], "agent tag, then id")
        XCTAssertEqual(order.members[F.carefeedNoRepo], ["np-a", "np-b"], "the no-repo block by agent tag")
        XCTAssertEqual(order.members[FocusListOrder.sectionKey(org: F.personal)], ["nc-1"])
        XCTAssertEqual(order.members[FocusListOrder.sectionKey(org: F.carefeed, repo: "Nostromo")], ["no-1"])
    }

    func testBuiltInsAreNeverInTheOrder() {
        let ordered = Set(F.seeded.members.values.flatMap { $0 })
        XCTAssertEqual(ordered, Set(F.all.filter { !$0.isBuiltIn }.map(\.id)))
    }

    // FL1a-1
    func testTheSeededOrderDrawsExactlyTheRowsThatNoOrderDraws() {
        let branches = ["ap-1": "main", "ap-2": "main", "zed-1": "feat/x"]
        let plain = buildNavRows(F.all, branchFor: { branches[$0.id] })
        let ordered = buildNavRows(F.all, branchFor: { branches[$0.id] }, order: F.seeded)

        XCTAssertEqual(ordered, plain, "same rows, same order, same words, no new header or control")
        XCTAssertEqual(buildNavRows(F.all, order: F.seeded), buildNavRows(F.all))
    }

    func testReconcilingAgainChangesNothing() {
        let moved = F.seeded.moveFocus(id: "ap-2", toIndex: 0).order
            .moveRepoGroup(org: F.carefeed, repo: "Zed", toIndex: 0).order

        XCTAssertEqual(FocusListOrder.reconcile(F.seeded, with: F.all), F.seeded)
        XCTAssertEqual(FocusListOrder.reconcile(moved, with: F.all), moved, "the operator's order is kept as is")
        XCTAssertEqual(FocusListOrder.reconcile(moved, with: Array(F.all.reversed())), moved,
                       "and does not depend on the order the focuses arrive in")
    }

    // FL1a-5: the group was seeded once and never moved; "aaa" would sort first if it were sorted again.
    func testANewFocusAppearsLastInItsGroupEvenWhenTheGroupWasNeverMoved() {
        let focuses = F.all + [F.focus("ap-0", "aaa", "admin-portal"), F.focus("np-0", "aaa", nil)]
        let order = FocusListOrder.reconcile(F.seeded, with: focuses)

        XCTAssertEqual(order.members[F.adminPortal], ["ap-3", "ap-1", "ap-2", "ap-0"])
        XCTAssertEqual(order.members[F.carefeedNoRepo], ["np-a", "np-b", "np-0"])
    }

    // FL1a-5
    func testAFocusInANewRepoAppearsLastAmongItsOrgsRepoGroups() {
        let focuses = F.all + [F.focus("new-1", "cody", "apples")]
        let order = FocusListOrder.reconcile(F.seeded, with: focuses)

        XCTAssertEqual(order.repoGroups[F.carefeed], ["Admin Portal", "Nostromo", "Zed", "Apples"])
        XCTAssertEqual(order.repoGroups[F.personal], ["Blog", "Side Project"], "another org is untouched")
    }

    // FL1a-6
    func testRemovedFocusesAndReposArePrunedAndARecreatedFocusAppearsLast() {
        let moved = F.seeded.moveFocus(id: "ap-2", toIndex: 0).order
        let without = F.all.filter { !["ap-2", "no-1"].contains($0.id) }

        let pruned = FocusListOrder.reconcile(moved, with: without)
        XCTAssertEqual(pruned.members[F.adminPortal], ["ap-3", "ap-1"])
        XCTAssertEqual(pruned.repoGroups[F.carefeed], ["Admin Portal", "Zed"])
        XCTAssertFalse(pruned.members.values.flatMap { $0 }.contains("no-1"))

        let recreated = FocusListOrder.reconcile(pruned, with: without + [F.focus("ap-new", "cody", "admin-portal"),
                                                                          F.focus("no-new", "redd", "nostromo")])
        XCTAssertEqual(recreated.members[F.adminPortal], ["ap-3", "ap-1", "ap-new"])
        XCTAssertEqual(recreated.repoGroups[F.carefeed], ["Admin Portal", "Zed", "Nostromo"])
    }
}

final class FocusListOrderMoveTests: XCTestCase {

    private typealias F = FocusListFixtures

    func testMovingAFocusChangesItsPlaceInItsRepoGroupOnly() {
        let seeded = F.seeded

        let (order, result) = seeded.moveFocus(id: "ap-3", by: 1)

        XCTAssertEqual(result, .moved(position: 2, of: 3, in: "Admin Portal"))
        XCTAssertEqual(order.members[F.adminPortal], ["ap-1", "ap-3", "ap-2"])
        XCTAssertEqual(order.repoGroups, seeded.repoGroups)
        XCTAssertEqual(order.members[F.carefeedNoRepo], seeded.members[F.carefeedNoRepo])
    }

    func testMovingPastEitherEndOfASectionIsAtEdgeAndChangesNothing() {
        let seeded = F.seeded
        for (id, delta) in [("ap-3", -1), ("ap-2", 1), ("np-a", -1), ("np-b", 1)] {
            let (order, result) = seeded.moveFocus(id: id, by: delta)
            XCTAssertEqual(result, .atEdge, "\(id) by \(delta)")
            XCTAssertEqual(order, seeded, "\(id) by \(delta)")
        }
    }

    func testMovingToAnIndexClampsAndStayingPutIsAtEdge() {
        let seeded = F.seeded

        let toEnd = seeded.moveFocus(id: "ap-3", toIndex: 99)
        XCTAssertEqual(toEnd.result, .moved(position: 3, of: 3, in: "Admin Portal"))
        XCTAssertEqual(toEnd.order.members[F.adminPortal], ["ap-1", "ap-2", "ap-3"])

        let toStart = seeded.moveFocus(id: "ap-2", toIndex: -5)
        XCTAssertEqual(toStart.result, .moved(position: 1, of: 3, in: "Admin Portal"))
        XCTAssertEqual(toStart.order.members[F.adminPortal], ["ap-2", "ap-3", "ap-1"])

        XCTAssertEqual(seeded.moveFocus(id: "ap-1", toIndex: 1).result, .atEdge)
        XCTAssertEqual(seeded.moveFocus(id: "ap-2", toIndex: 99).result, .atEdge)
    }

    func testAMoveInTheNoRepoBlockNamesTheOrg() {
        let (order, result) = F.seeded.moveFocus(id: "np-a", by: 1)

        XCTAssertEqual(result, .moved(position: 2, of: 2, in: F.carefeed))
        XCTAssertEqual(order.members[F.carefeedNoRepo], ["np-b", "np-a"])
    }

    // FL1a-3: a lone focus's row is its repo group's row.
    func testMovingTheOnlyFocusOfARepoMovesTheRepoGroup() {
        let seeded = F.seeded

        let (order, result) = seeded.moveFocus(id: "no-1", by: 1)

        XCTAssertEqual(result, .moved(position: 3, of: 3, in: F.carefeed))
        XCTAssertEqual(order.repoGroups[F.carefeed], ["Admin Portal", "Zed", "Nostromo"])
        XCTAssertEqual(order.repoGroups[F.personal], seeded.repoGroups[F.personal])

        let toTop = seeded.moveFocus(id: "no-1", toIndex: 0)
        XCTAssertEqual(toTop.result, .moved(position: 1, of: 3, in: F.carefeed))
        XCTAssertEqual(toTop.order.repoGroups[F.carefeed], ["Nostromo", "Admin Portal", "Zed"])
    }

    func testMovingARepoGroupReordersItAmongItsOrgsGroupsAndKeepsItsMembers() {
        let seeded = F.seeded

        let down = seeded.moveRepoGroup(org: F.carefeed, repo: "Admin Portal", by: 1)
        XCTAssertEqual(down.result, .moved(position: 2, of: 3, in: F.carefeed))
        XCTAssertEqual(down.order.repoGroups[F.carefeed], ["Nostromo", "Admin Portal", "Zed"])
        XCTAssertEqual(down.order.repoGroups[F.personal], ["Blog", "Side Project"])
        XCTAssertEqual(down.order.members, seeded.members)

        let last = seeded.moveRepoGroup(org: F.carefeed, repo: "Admin Portal", toIndex: 99)
        XCTAssertEqual(last.result, .moved(position: 3, of: 3, in: F.carefeed))
        XCTAssertEqual(last.order.repoGroups[F.carefeed], ["Nostromo", "Zed", "Admin Portal"])

        XCTAssertEqual(seeded.moveRepoGroup(org: F.carefeed, repo: "Admin Portal", by: -1).result, .atEdge)
        XCTAssertEqual(seeded.moveRepoGroup(org: F.carefeed, repo: "Zed", by: 1).result, .atEdge)
        XCTAssertEqual(seeded.moveRepoGroup(org: F.carefeed, repo: "Zed", toIndex: 2).result, .atEdge)
    }

    // FL1a-4
    func testBuiltInsAreNotMovable() {
        let seeded = F.seeded
        for focus in Focus.builtIns {
            for moved in [seeded.moveFocus(id: focus.id, by: 1), seeded.moveFocus(id: focus.id, by: -1),
                          seeded.moveFocus(id: focus.id, toIndex: 0)] {
                XCTAssertEqual(moved.result, .notMovable, focus.id)
                XCTAssertEqual(moved.order, seeded, focus.id)
            }
        }
    }

    // FL1a-4
    func testNoMoveCanPutAFocusAboveOrBetweenTheBuiltIns() {
        var order = F.seeded
        for focus in F.all where !focus.isBuiltIn {
            order = order.moveFocus(id: focus.id, toIndex: 0).order
        }

        let rows = F.sequence(buildNavRows(F.all, order: order))

        XCTAssertEqual(Array(rows.prefix(5)), ["org:CAREFEED", "fred", "mother", "perri", "teri"])
        let personal = rows.firstIndex(of: "org:PERSONAL")
        XCTAssertNotNil(personal)
        if let personal { XCTAssertEqual(rows[personal + 1], "huey") }
    }
}
