import XCTest
import AppKit
import SwiftUI

// The Perri decisions pane inside the SwiftUI queue, the way the app hosts it.
//
// This is the repro for the SIGABRT in `PerriDecisionsPaneHost.sizeThatFits`: SwiftUI asked the pane for its size
// during a graph update (from a `LazyVStack` in a `ScrollView`), the pane laid itself out on screen to answer, and
// AttributeGraph aborted ("set during update"). It showed on relaunch, when tabs came back with decision cards.
//
// What a person sees, and what these tests hold the pane to:
//   1. Hosting the pane with cards, an open confirmation and a changing width does not abort.
//   2. The pane is as tall as its content: what sits below it starts where the pane's content ends, and none of the
//      pane is cut off. Wrapped text makes it taller at a narrow width.
//   3. The height follows the content: a decision added, removed or confirmed changes it.
//   4. It settles: once the height is right, nothing keeps moving.
//
// The height may take a few run-loop turns to arrive after a change, so every check waits for the layout to settle.

// MARK: - Fake transport and builders (a small copy of what `PerriCardGateTests` uses)

private final class QuietPerriTransport: PerriDecisionsTransport {
    var supportsPerriDecisions = true
    var supportsPerriRun = true
    var isOperatorVerified = true
    func perriDecisionsGet(requestId: String) -> Bool { true }
    func perriRunGet(requestId: String) -> Bool { true }
    func perriRunStart(requestId: String) -> Bool { true }
    func perriRunStop(requestId: String) -> Bool { true }
    func perriDecisionAnswer(requestId: String, decisionId: String, answer: PerriAnswer) -> Bool { true }
}

private func decision(_ id: String, _ number: Int, reasoning: String = "",
                      repo: String = "sample-org/sample-app") -> PerriDecisionWire {
    let pr = PerriDecisionPrWire(repo: repo, number: number, title: "Sample change \(number)",
                                 author: "sample-author", changedLines: 418, ci: .success)
    return PerriDecisionWire(id: id, kind: .single, prs: [pr], recommendation: .requestChanges, reasoning: reasoning,
                             draft: nil, state: .open, answered: nil, answers: [.requestChanges, .approve, .leave],
                             offeredAtMs: 0)
}

private let longReasoning = Array(repeating: "The status filter now ignores referrals that were archived, and the "
                                  + "migration does not backfill the old rows, so counts will drift.", count: 4)
    .joined(separator: " ")

private func list(_ decisions: [PerriDecisionWire]) -> ServerMsg {
    .perriDecisions(PerriDecisionsFrame(decisions: decisions))
}

// MARK: - Hosting

/// A plain view the test can find: it stands for whatever sits below the pane in the queue.
private final class BelowMarkerView: NSView {}

private struct BelowMarker: NSViewRepresentable {
    func makeNSView(context: Context) -> BelowMarkerView { BelowMarkerView() }
    func updateNSView(_ view: BelowMarkerView, context: Context) {}
}

/// The queue's shape: the pane first in a lazy stack in a scroll view, then something else.
private struct QueueRoot: View {
    let store: PerriDecisionsStore
    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0) {
                PerriDecisionsSection(store: store, queueWaiting: 3)
                BelowMarker().frame(height: 20)
            }
        }
    }
}

/// Where things are, measured downwards from the top of the hosting view, rounded so "did not move" is `==`.
private struct Geometry: Equatable {
    var paneTop: CGFloat
    var paneBottom: CGFloat
    var paneWidth: CGFloat
    /// The bottom of the pane's last visible part: where its content ends.
    var contentBottom: CGFloat
    /// The top of what sits below the pane (-1 when it is not built yet).
    var belowTop: CGFloat
    var paneHeight: CGFloat { paneBottom - paneTop }
}

@MainActor
final class PerriDecisionsPaneHostingTests: MouseQueueTestCase {

    private struct Rig {
        let window: NSWindow
        let hosting: NSHostingView<QueueRoot>
        let store: PerriDecisionsStore
    }

    private func makeRig(_ decisions: [PerriDecisionWire], width: CGFloat = 640) -> Rig {
        let window = GestureFixtures.offscreenWindow(size: NSSize(width: width, height: 2000))
        let transport = QuietPerriTransport()
        let store = PerriDecisionsStore(transport: transport, makeId: { UUID().uuidString })
        store.connectionChanged(connected: true, decisionsSupported: true, runSupported: true)
        store.handle(list(decisions))
        let hosting = NSHostingView(rootView: QueueRoot(store: store))
        window.contentView = hosting
        let rig = Rig(window: window, hosting: hosting, store: store)
        addTeardownBlock { @MainActor in
            window.contentView = nil
            window.close()
            _ = (transport, store)   // kept alive until the test ends
        }
        relayout(rig)
        DSS.pump()
        return rig
    }

    private func relayout(_ rig: Rig) {
        rig.hosting.layoutSubtreeIfNeeded()
        rig.hosting.displayIfNeeded()
        rig.window.displayIfNeeded()
    }

    private func resize(_ rig: Rig, to width: CGFloat) {
        rig.window.setContentSize(NSSize(width: width, height: 2000))
        relayout(rig)
    }

    private func find<V: NSView>(_ type: V.Type, in view: NSView) -> V? {
        if let hit = view as? V { return hit }
        for sub in view.subviews { if let hit = find(type, in: sub) { return hit } }
        return nil
    }

    private func pane(_ rig: Rig) -> PerriDecisionsPaneView? { find(PerriDecisionsPaneView.self, in: rig.hosting) }

    /// `view`'s top and bottom, measured downwards from the top of the hosting view.
    private func span(_ view: NSView, _ rig: Rig) -> (top: CGFloat, bottom: CGFloat) {
        let r = rig.hosting.convert(view.bounds, from: view)
        if rig.hosting.isFlipped { return (r.minY, r.maxY) }
        let h = rig.hosting.bounds.height
        return (h - r.maxY, h - r.minY)
    }

    private func geometry(_ rig: Rig) -> Geometry? {
        guard let pane = pane(rig) else { return nil }
        let p = span(pane, rig)
        let last = pane.arrangedSubviews.last { !$0.isHidden }
        let below = find(BelowMarkerView.self, in: rig.hosting).map { span($0, rig).top } ?? -1
        func r(_ x: CGFloat) -> CGFloat { (x * 100).rounded() / 100 }
        return Geometry(paneTop: r(p.top), paneBottom: r(p.bottom), paneWidth: r(pane.frame.width),
                        contentBottom: r(last.map { span($0, rig).bottom } ?? p.bottom), belowTop: r(below))
    }

    /// Lays out and draws until the geometry has not moved for a while, then returns it.
    @discardableResult
    private func settle(_ rig: Rig, timeout: TimeInterval = 5, file: StaticString = #filePath,
                        line: UInt = #line) -> Geometry {
        var last = geometry(rig)
        var calm = 0
        let calmTurns = 8
        let deadline = Date().addingTimeInterval(timeout)
        while calm < calmTurns, Date() < deadline {
            relayout(rig)
            spin(0.03)
            let now = geometry(rig)
            if now == last { calm += 1 } else { calm = 0; last = now }
        }
        XCTAssertGreaterThanOrEqual(calm, calmTurns, "the layout never settled", file: file, line: line)
        guard let last else {
            XCTFail("no pane in the hosted queue", file: file, line: line)
            return Geometry(paneTop: 0, paneBottom: 0, paneWidth: 0, contentBottom: 0, belowTop: -1)
        }
        return last
    }

    /// The pane is as tall as its content, and what is below it starts where it ends.
    private func assertTight(_ g: Geometry, _ what: String, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertGreaterThan(g.paneHeight, 1, "\(what): the pane has a height", file: file, line: line)
        XCTAssertEqual(g.contentBottom, g.paneBottom, accuracy: 1,
                       "\(what): the pane ends where its content ends (cut off, or empty space below)",
                       file: file, line: line)
        XCTAssertEqual(g.belowTop, g.paneBottom, accuracy: 1,
                       "\(what): what is below the pane starts right under it", file: file, line: line)
    }

    private func openConfirmation(_ rig: Rig, _ id: String, file: StaticString = #filePath,
                                  line: UInt = #line) throws -> PerriDecisionCardView {
        let pane = try XCTUnwrap(self.pane(rig), "no pane", file: file, line: line)
        let card = try XCTUnwrap(pane.decisionCards.first { $0.decision.id == id }, "no card for \(id)",
                                 file: file, line: line)
        XCTAssertTrue(card.window === rig.window, "the card for \(id) is on screen", file: file, line: line)
        let answer = try XCTUnwrap(card.answerButtons.first, "no answer button on \(id)", file: file, line: line)
        // Stamped now on the real clock: the pane's gate refuses an event older than a second.
        DSS.humanClick(answer, in: rig.window)
        XCTAssertNotNil(card.postButton, "a confirmation is open on \(id)", file: file, line: line)
        return card
    }

    // MARK: Tests

    func testHostingCardsWithAnOpenConfirmationSurvivesWidthChangesAndTheHeightFollows() throws {
        let rig = makeRig([decision("a", 101, reasoning: longReasoning), decision("b", 102), decision("c", 103)])
        assertTight(settle(rig), "on first appearance")

        let card = try openConfirmation(rig, "a")
        assertTight(settle(rig), "with a confirmation open")

        var heights: [CGFloat: CGFloat] = [:]
        for width in [CGFloat(420), 900, 640, 420, 900] {
            resize(rig, to: width)
            let g = settle(rig)
            assertTight(g, "at width \(Int(width))")
            XCTAssertEqual(g.paneWidth, width, accuracy: 1, "the pane takes the width it is offered")
            heights[width] = g.paneHeight
        }
        XCTAssertGreaterThan(try XCTUnwrap(heights[420]), try XCTUnwrap(heights[900]),
                             "wrapped text makes the pane taller when narrow")
        XCTAssertNotNil(card.postButton, "laying out again does not close the confirmation")
    }

    func testThePaneGrowsWhenADecisionIsAddedAndShrinksWhenTheyAreGone() {
        let rig = makeRig([decision("a", 101)])
        let one = settle(rig)
        assertTight(one, "one decision")

        rig.store.handle(list([decision("a", 101), decision("b", 102), decision("c", 103)]))
        DSS.pump()
        let three = settle(rig)
        assertTight(three, "three decisions")
        XCTAssertGreaterThan(three.paneHeight, one.paneHeight + 20, "a decision adds a card")

        rig.store.handle(list([]))
        DSS.pump()
        let none = settle(rig)
        assertTight(none, "no decisions")
        XCTAssertLessThan(none.paneHeight, one.paneHeight - 20, "without decisions only the review card is left")
    }

    func testThePaneFollowsAConfirmationOpeningOnACard() throws {
        // A short confirmation ("Request changes on <repo> #101?") sits in the answer buttons' row at their height.
        // A long repo name wraps it over several lines (it wraps at 320 pt), so the card grows when it opens.
        let longRepo = "sample-org/sample-application-with-a-considerably-longer-repository-name-that-wraps"
        let rig = makeRig([decision("a", 101, repo: longRepo), decision("b", 102)])
        let before = settle(rig)
        assertTight(before, "before")

        _ = try openConfirmation(rig, "a")
        let after = settle(rig)
        assertTight(after, "with a confirmation")
        XCTAssertGreaterThan(after.paneHeight, before.paneHeight, "the confirmation takes room")
    }

    func testOnceSettledTheLayoutStaysPut() throws {
        let rig = makeRig([decision("a", 101, reasoning: longReasoning), decision("b", 102)])
        _ = try openConfirmation(rig, "a")
        let settled = settle(rig)

        let deadline = Date().addingTimeInterval(0.3)
        while Date() < deadline {
            relayout(rig)
            spin(0.02)
            XCTAssertEqual(geometry(rig), settled, "nothing moves after it settled")
        }
    }
}
