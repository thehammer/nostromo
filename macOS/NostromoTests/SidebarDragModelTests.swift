import XCTest
import AppKit

// Mouse drag-to-reorder in the sidebar, the rules without any view (SidebarDrag.swift): what a press drags,
// where it may be dropped, where the insertion line goes, and how a drop is re-resolved against a list that
// changed mid-drag. Rows come from `buildNavRows` over `FocusListFixtures`, stacked like the real list
// (flipped: y grows downwards) with made-up heights.
//
// Carefeed: fred, mother, perri, teri, np-a, np-b, [Admin Portal: ap-3, ap-1, ap-2], no-1 (Nostromo, alone),
// [Zed: zed-1, zed-2]. Personal: huey, nc-1, [Blog: blog-1, blog-2], side-1 (Side Project, alone).

final class SidebarDragModelTests: XCTestCase {

    private typealias F = FocusListFixtures

    private struct List {
        let rows: [NavRow]
        let frames: [CGRect]
        let snapshot: SidebarDragSnapshot

        func focus(_ id: String, file: StaticString = #filePath, line: UInt = #line) throws -> CGRect {
            let index = rows.firstIndex { if case .focus(let f, _, _, _) = $0 { return f.id == id } else { return false } }
            return frames[try XCTUnwrap(index, "row \(id)", file: file, line: line)]
        }

        func header(_ repo: String, file: StaticString = #filePath, line: UInt = #line) throws -> CGRect {
            let index = rows.firstIndex { $0 == .repoHeader(repo) }
            return frames[try XCTUnwrap(index, "header \(repo)", file: file, line: line)]
        }

        var orgHeaders: [CGRect] {
            zip(rows, frames).compactMap { row, frame -> CGRect? in
                if case .orgHeader = row { return frame } else { return nil }
            }
        }
    }

    private func makeList() -> List {
        let rows = buildNavRows(F.all, order: F.seeded)
        var y: CGFloat = 0
        let frames: [CGRect] = rows.map { row in
            let height: CGFloat
            switch row {
            case .orgHeader: height = 20
            case .repoHeader: height = 24
            case .focus(let focus, _, _, _): height = focus.isBuiltIn ? 40 : 30
            }
            defer { y += height }
            return CGRect(x: 0, y: y, width: 200, height: height)
        }
        return List(rows: rows, frames: frames, snapshot: SidebarDragSnapshot(rows: rows, frames: frames))
    }

    private let builtInIds = ["fred", "mother", "perri", "teri", "huey"]

    private let adminPortal = DragSubject.repoGroup(org: "Carefeed", repo: "Admin Portal")
    private let adminPortalScope = DropScope.focuses(sectionKey: FocusListFixtures.adminPortal)
    private let noRepoScope = DropScope.focuses(sectionKey: FocusListFixtures.carefeedNoRepo)
    private let carefeedGroups = DropScope.repoGroups(org: "Carefeed")

    /// A point in the upper or lower half of a frame.
    private func upper(_ frame: CGRect) -> CGFloat { frame.minY + frame.height * 0.25 }
    private func lower(_ frame: CGRect) -> CGFloat { frame.minY + frame.height * 0.75 }

    // MARK: - Threshold

    func testFL1b_5_aPressBecomesADragOnlyFourPointsFromWhereItStarted() {
        let start = CGPoint(x: 100, y: 100)
        XCTAssertEqual(SidebarDrag.threshold, 4)
        XCTAssertFalse(SidebarDrag.isDrag(from: start, to: start))
        XCTAssertFalse(SidebarDrag.isDrag(from: start, to: CGPoint(x: 103.9, y: 100)))
        XCTAssertFalse(SidebarDrag.isDrag(from: start, to: CGPoint(x: 102, y: 102)), "2.8 pt")
        XCTAssertTrue(SidebarDrag.isDrag(from: start, to: CGPoint(x: 104, y: 100)))
        XCTAssertTrue(SidebarDrag.isDrag(from: start, to: CGPoint(x: 100, y: 96)))
        XCTAssertTrue(SidebarDrag.isDrag(from: start, to: CGPoint(x: 97, y: 97)), "distance, not one axis: 4.2 pt")
    }

    // MARK: - What a press drags

    func testFL1b_1_aPressDragsTheFocusAHeaderOrALoneRepoRowDragsTheRepoGroup() throws {
        let list = makeList()
        let expected: [(CGRect, DragSubject)] = [
            (try list.focus("ap-1"), .focus("ap-1")),
            (try list.focus("np-a"), .focus("np-a")),
            (try list.focus("nc-1"), .focus("nc-1")),
            (try list.header("Admin Portal"), adminPortal),
            (try list.header("Blog"), .repoGroup(org: "Personal", repo: "Blog")),
            (try list.focus("no-1"), .repoGroup(org: "Carefeed", repo: "Nostromo")),
            (try list.focus("side-1"), .repoGroup(org: "Personal", repo: "Side Project")),
        ]
        for (frame, subject) in expected {
            XCTAssertEqual(list.snapshot.subject(atY: frame.midY), subject)
            XCTAssertEqual(list.snapshot.frame(of: subject), frame, "\(subject)")
        }
    }

    func testFL1b_4_builtInsOrgHeadersAndEmptySpaceDragNothing() throws {
        let list = makeList()
        for id in builtInIds {
            XCTAssertNil(list.snapshot.subject(atY: try list.focus(id).midY), id)
        }
        XCTAssertEqual(list.orgHeaders.count, 2, "precondition")
        for header in list.orgHeaders {
            XCTAssertNil(list.snapshot.subject(atY: header.midY))
        }
        XCTAssertNil(list.snapshot.subject(atY: -5))
        XCTAssertNil(list.snapshot.subject(atY: list.frames.last!.maxY + 10))
    }

    func testFL1b_1_eachScopeListsItsEntriesInOrder() {
        let snapshot = makeList().snapshot
        XCTAssertEqual(snapshot.ids(in: adminPortalScope), ["ap-3", "ap-1", "ap-2"])
        XCTAssertEqual(snapshot.ids(in: noRepoScope), ["np-a", "np-b"], "built-ins are not entries")
        XCTAssertEqual(snapshot.ids(in: carefeedGroups), ["Admin Portal", "Nostromo", "Zed"])
        XCTAssertEqual(snapshot.ids(in: .repoGroups(org: "Personal")), ["Blog", "Side Project"])
    }

    // MARK: - Where it may go

    func testFL1b_3_theOnlyLegalGapsAreThoseOfTheSubjectsOwnSection() {
        let snapshot = makeList().snapshot
        let cases: [(DragSubject, DropScope, Int)] = [
            (.focus("ap-1"), adminPortalScope, 3),
            (.focus("np-a"), noRepoScope, 2),
            (adminPortal, carefeedGroups, 3),
            (.repoGroup(org: "Personal", repo: "Side Project"), .repoGroups(org: "Personal"), 2),
        ]
        for (subject, scope, count) in cases {
            let targets = SidebarDrag.legalTargets(for: subject, in: snapshot)
            XCTAssertTrue(targets.allSatisfy { $0.scope == scope }, "\(subject): \(targets)")
            XCTAssertEqual(targets.map(\.index).sorted(), Array(0 ... count), "\(subject)")
        }
    }

    func testFL1b_1_overItsOwnSectionTheUpperHalfOfARowIsTheGapBeforeItAndTheLowerHalfTheGapAfter() throws {
        let list = makeList()
        let (first, second, last) = (try list.focus("ap-3"), try list.focus("ap-1"), try list.focus("ap-2"))
        let header = try list.header("Admin Portal")
        let expected: [(CGFloat, Int)] = [
            (header.midY, 0), (upper(first), 0), (lower(first), 1), (upper(second), 1), (lower(second), 2), (lower(last), 3),
        ]
        for (y, index) in expected {
            XCTAssertEqual(SidebarDrag.target(for: .focus("ap-1"), atY: y, in: list.snapshot),
                           DropTarget(scope: adminPortalScope, index: index), "y \(y)")
        }

        XCTAssertEqual(SidebarDrag.target(for: .focus("np-a"), atY: lower(try list.focus("np-b")), in: list.snapshot),
                       DropTarget(scope: noRepoScope, index: 2))
        XCTAssertEqual(SidebarDrag.target(for: .focus("np-b"), atY: upper(try list.focus("np-a")), in: list.snapshot),
                       DropTarget(scope: noRepoScope, index: 0))
    }

    func testFL1b_2_aRepoGroupMovesOnlyBetweenWholeGroupBlocksOfItsOrg() throws {
        let list = makeList()
        let nostromo = try list.focus("no-1")
        let expected: [(CGFloat, Int)] = [
            (try list.header("Admin Portal").midY, 0),
            (try list.focus("ap-3").midY, 0),       // upper half of the whole block, not of the row
            (lower(try list.focus("ap-2")), 1),     // lower half of the block
            (upper(nostromo), 1),
            (lower(nostromo), 2),
            (try list.header("Zed").midY, 2),
            (lower(try list.focus("zed-2")), 3),
        ]
        for (y, index) in expected {
            XCTAssertEqual(SidebarDrag.target(for: adminPortal, atY: y, in: list.snapshot),
                           DropTarget(scope: carefeedGroups, index: index), "y \(y)")
        }
    }

    func testFL1b_3_anywhereOutsideItsOwnRegionThereIsNoTarget() throws {
        let list = makeList()
        let orgHeaders = list.orgHeaders.map(\.midY)
        let outside = orgHeaders + [-5, list.frames.last!.maxY + 10]

        let forAFocus = try outside + [list.focus("np-b").midY, list.focus("no-1").midY,
                                       list.header("Zed").midY, list.focus("zed-1").midY,
                                       list.focus("blog-1").midY]
        for y in forAFocus {
            XCTAssertNil(SidebarDrag.target(for: .focus("ap-1"), atY: y, in: list.snapshot), "focus at y \(y)")
        }

        let forAGroup = try outside + [list.focus("np-b").midY, list.header("Blog").midY, list.focus("side-1").midY]
        for y in forAGroup {
            XCTAssertNil(SidebarDrag.target(for: adminPortal, atY: y, in: list.snapshot), "group at y \(y)")
        }
    }

    func testFL1b_4_noSubjectGetsALineAboveOrBetweenTheBuiltIns() throws {
        let list = makeList()
        let carefeedFloor = try list.focus("teri").maxY
        let personalFloor = try list.focus("huey").maxY
        let subjects: [(DragSubject, CGFloat)] = [
            (.focus("np-a"), carefeedFloor), (.focus("ap-1"), carefeedFloor), (adminPortal, carefeedFloor),
            (.repoGroup(org: "Carefeed", repo: "Nostromo"), carefeedFloor),
            (.focus("nc-1"), personalFloor), (.focus("blog-1"), personalFloor),
            (.repoGroup(org: "Personal", repo: "Blog"), personalFloor),
        ]
        for (subject, floor) in subjects {
            let targets = SidebarDrag.legalTargets(for: subject, in: list.snapshot)
            XCTAssertFalse(targets.isEmpty, "precondition: \(subject)")
            for target in targets {
                XCTAssertGreaterThanOrEqual(list.snapshot.lineY(for: target), floor, "\(subject) \(target)")
            }
            for id in builtInIds {
                XCTAssertNil(SidebarDrag.target(for: subject, atY: try list.focus(id).midY, in: list.snapshot),
                             "\(subject) over \(id)")
            }
        }
    }

    func testFL1b_3_anEntryWithNothingToMoveAmongGetsNoLine() throws {
        let list = makeList()
        let only = try list.focus("nc-1")   // Personal's one no-repo focus

        XCTAssertNil(SidebarDrag.target(for: .focus("nc-1"), atY: only.midY, in: list.snapshot))
    }

    // MARK: - The line

    func testFL1b_12_theLineSitsOnTopOfTheEntryAfterTheGapOrUnderTheLastOne() throws {
        let list = makeList()
        let expected: [(DropScope, Int, CGFloat)] = [
            (adminPortalScope, 0, try list.focus("ap-3").minY),
            (adminPortalScope, 1, try list.focus("ap-1").minY),
            (adminPortalScope, 3, try list.focus("ap-2").maxY),
            (carefeedGroups, 0, try list.header("Admin Portal").minY),
            (carefeedGroups, 1, try list.focus("no-1").minY),
            (carefeedGroups, 2, try list.header("Zed").minY),
            (carefeedGroups, 3, try list.focus("zed-2").maxY),
        ]
        for (scope, index, y) in expected {
            XCTAssertEqual(list.snapshot.lineY(for: DropTarget(scope: scope, index: index)), y, "\(scope) \(index)")
        }
        XCTAssertTrue(list.snapshot.isIndented(DropTarget(scope: adminPortalScope, index: 1)))
        XCTAssertFalse(list.snapshot.isIndented(DropTarget(scope: noRepoScope, index: 1)))
        XCTAssertFalse(list.snapshot.isIndented(DropTarget(scope: carefeedGroups, index: 1)))
    }

    // MARK: - A list that changed mid-drag

    private func resolve(_ gap: Int, _ snapshot: [String], _ subject: String, _ current: [String]) -> Int? {
        SidebarDrag.resolvedIndex(gap: gap, snapshot: snapshot, subject: subject, current: current)
    }

    func testFL1b_10_onAnUnchangedListTheGapBecomesTheSubjectsFinalPlace() {
        let list = ["a", "b", "c", "d"]
        XCTAssertEqual(resolve(3, list, "a", list), 2, "after c: b c a d")
        XCTAssertEqual(resolve(1, list, "d", list), 1, "after a: a d b c")
        XCTAssertEqual(resolve(0, list, "c", list), 0)
        XCTAssertEqual(resolve(0, list, "a", list), 0, "where it is")
        XCTAssertEqual(resolve(4, list, "a", list), 3)
        XCTAssertEqual(resolve(1, list, "b", list), 1, "the gap just above itself")
        XCTAssertEqual(resolve(2, list, "b", list), 1, "the gap just below itself")
    }

    func testFL1b_10_theDropFollowsTheNeighboursAimedAtNotTheNumber() {
        // A new entry at the end stays last.
        XCTAssertEqual(resolve(3, ["a", "b", "c"], "a", ["a", "b", "c", "new"]), 2)
        // Something above both neighbours left: still between b and c.
        XCTAssertEqual(resolve(2, ["a", "b", "c", "s"], "s", ["b", "c", "s"]), 1)
        // The one above the gap left: before the one below it.
        XCTAssertEqual(resolve(2, ["a", "b", "c", "s"], "s", ["a", "c", "s"]), 1)
        XCTAssertEqual(resolve(2, ["a", "b", "c", "s"], "s", ["x", "a", "c", "s"]), 2)
        // Both left: the gap itself, clamped.
        XCTAssertEqual(resolve(1, ["b", "c", "s"], "s", ["s", "d", "e"]), 1)
        XCTAssertEqual(resolve(3, ["a", "b", "c", "s"], "s", ["s", "d"]), 1)
    }

    func testFL1b_10_thereIsNoPlaceForASubjectThatIsGoneOrAlone() {
        XCTAssertNil(resolve(1, ["a", "b", "c"], "a", ["b", "c"]), "the dragged entry left")
        XCTAssertNil(resolve(1, ["a", "b"], "a", ["a"]), "nothing to move among")
        XCTAssertNil(resolve(1, ["a", "b"], "a", []))
    }

    // MARK: - Auto-scroll

    func testFL1b_7_autoScrollRunsOnlyNearTheEdgesAndFasterNearerToThem() {
        func speed(_ y: CGFloat) -> CGFloat { SidebarDrag.autoScrollSpeed(pointerY: y, visibleHeight: 400) }

        XCTAssertLessThan(speed(20), 0, "near the top: upwards")
        XCTAssertLessThan(speed(2), speed(20), "faster nearer the top")
        XCTAssertGreaterThan(speed(380), 0, "near the bottom: downwards")
        XCTAssertGreaterThan(speed(398), speed(380), "faster nearer the bottom")
        for y: CGFloat in [30, 200, 370] {
            XCTAssertEqual(speed(y), 0, "not near an edge: \(y)")
        }
        XCTAssertEqual(speed(-5), 0, "above the list")
        XCTAssertEqual(speed(405), 0, "below the list")
    }
}
