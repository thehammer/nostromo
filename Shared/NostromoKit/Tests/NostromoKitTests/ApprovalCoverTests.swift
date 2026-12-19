// NostromoKit — ApprovalCoverTests.swift
//
// "A cover over the chat means nothing under it has been read." What these guard:
//   * `ApprovalEndVisibility.endIsVisible`: a null, an infinite or an empty visible area is NOT visible
//     (fail closed; there is no fallback to "the whole window");
//   * `ApprovalEndVisibility.cardArea`: empty while any cover is up; otherwise exactly the area
//     `ConversationScroll.cardVisibleArea` gives;
//   * the card's rule, simulated exactly as the card does it on every geometry or area change
//     (`geometryReported`, then `endBecameVisible` if the end is visible, else `endLeftScreen`): a real
//     area with the end inside reads only after one continuous second; a cover that appears mid-second
//     restarts it and, once gone, a full fresh second is needed; with a cover up the gate never
//     completes however long it waits;
//   * `ChatCovers`: `anyUp` is true while at least one key is up, and a key is one vote, not a count;
//   * the composer: a taller composer (tray open) shrinks the chat area, and an end that was visible
//     just above the short composer is not visible above the tall one.
//
// Time is ContinuousClock instants offset by hand; nothing sleeps.

import XCTest
import CoreGraphics
@testable import NostromoKit

final class ApprovalCoverTests: XCTestCase {

    private let base = ContinuousClock.now
    private func at(_ ms: Int) -> ContinuousClock.Instant { base + .milliseconds(ms) }

    private let digest = "d1"
    private let chat = CGRect(x: 0, y: 100, width: 400, height: 600)
    private let box = CGRect(x: 0, y: 400, width: 400, height: 200)      // ends at 600
    private let endMarker = CGRect(x: 0, y: 580, width: 400, height: 0)

    /// What the card does on every geometry or area change.
    private func report(_ gate: inout ReadToEndGate, area: CGRect, marker: CGRect? = nil, box: CGRect? = nil,
                        at instant: ContinuousClock.Instant) {
        gate.geometryReported(digest: digest)
        if ApprovalEndVisibility.endIsVisible(marker: marker ?? endMarker, textBox: box ?? self.box, visibleArea: area) {
            gate.endBecameVisible(digest: digest, at: instant)
        } else {
            gate.endLeftScreen(digest: digest, at: instant)
        }
    }

    private func newGate() -> ReadToEndGate {
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: digest, at: at(0))
        return gate
    }

    // MARK: - No area means not visible

    func testANullAnInfiniteOrAnEmptyAreaMeansTheEndIsNotVisible() {
        for area in [CGRect.null, CGRect.infinite, CGRect.zero, CGRect(x: 0, y: 300, width: 0, height: 500),
                     CGRect(x: 0, y: 300, width: 400, height: 0)] {
            XCTAssertFalse(ApprovalEndVisibility.endIsVisible(marker: endMarker, textBox: box, visibleArea: area),
                           "\(area)")
        }
    }

    func testARealAreaWithTheEndInsideIsVisible() {
        XCTAssertTrue(ApprovalEndVisibility.endIsVisible(marker: endMarker, textBox: box, visibleArea: chat))
    }

    // MARK: - cardArea

    func testWithACoverUpTheCardAreaIsEmptyWhateverTheChatAndTheButton() {
        for shown in [true, false] {
            let area = ApprovalEndVisibility.cardArea(chat: chat, latestButtonShown: shown, coverUp: true)
            XCTAssertTrue(area.isEmpty, "shown=\(shown)")
            XCTAssertFalse(ApprovalEndVisibility.endIsVisible(marker: endMarker, textBox: box, visibleArea: area))
        }
    }

    func testWithNoCoverTheCardAreaIsTheLatestAwareArea() {
        for shown in [true, false] {
            XCTAssertEqual(ApprovalEndVisibility.cardArea(chat: chat, latestButtonShown: shown, coverUp: false),
                           ConversationScroll.cardVisibleArea(chat: chat, latestButtonShown: shown), "shown=\(shown)")
        }
    }

    // MARK: - The card's rule with covers

    func testAnEndInsideARealAreaIsReadOnlyAfterOneContinuousSecond() {
        var gate = newGate()
        let area = ApprovalEndVisibility.cardArea(chat: chat, latestButtonShown: false, coverUp: false)

        report(&gate, area: area, at: at(100))
        XCTAssertFalse(gate.isRead(digest: digest, at: at(100)))
        report(&gate, area: area, at: at(600))                     // a repeated report changes nothing
        XCTAssertFalse(gate.isRead(digest: digest, at: at(1_099)))
        XCTAssertTrue(gate.isRead(digest: digest, at: at(1_100)))
    }

    func testACoverAppearingPartWayThroughTheSecondRestartsItAndNeedsAFullFreshSecondAfterwards() {
        var gate = newGate()
        let open = ApprovalEndVisibility.cardArea(chat: chat, latestButtonShown: false, coverUp: false)
        let covered = ApprovalEndVisibility.cardArea(chat: chat, latestButtonShown: false, coverUp: true)
        report(&gate, area: open, at: at(0))

        report(&gate, area: covered, at: at(600))                  // the menu comes up
        XCTAssertFalse(gate.isRead(digest: digest, at: at(1_000)), "the first second would have ended here")
        XCTAssertFalse(gate.isRead(digest: digest, at: at(5_000)))

        report(&gate, area: open, at: at(5_000))                   // the menu goes away
        XCTAssertFalse(gate.isRead(digest: digest, at: at(5_000)))
        XCTAssertFalse(gate.isRead(digest: digest, at: at(5_999)), "a full fresh second from that moment")
        XCTAssertTrue(gate.isRead(digest: digest, at: at(6_000)))
    }

    func testWithACoverUpTheCardIsNeverReadHoweverLongAndHoweverOftenGeometryIsReported() {
        var gate = newGate()
        let covered = ApprovalEndVisibility.cardArea(chat: chat, latestButtonShown: false, coverUp: true)

        for ms in stride(from: 0, through: 10_000, by: 250) {
            report(&gate, area: covered, at: at(ms))
            XCTAssertFalse(gate.isRead(digest: digest, at: at(ms)), "\(ms) ms")
        }
        XCTAssertFalse(gate.isRead(digest: digest, at: at(60_000)))
    }

    func testACoverUpFromTheStartMeansTheCardIsNotReadEvenOnceItsEndWouldBeOnScreen() {
        var gate = newGate()
        let covered = ApprovalEndVisibility.cardArea(chat: chat, latestButtonShown: true, coverUp: true)
        report(&gate, area: covered, at: at(0))
        report(&gate, area: covered, at: at(2_000))

        XCTAssertFalse(gate.isRead(digest: digest, at: at(3_000)))
    }

    // MARK: - ChatCovers

    @MainActor
    func testNoCoverIsUpAtFirst() {
        XCTAssertFalse(ChatCovers().anyUp)
    }

    @MainActor
    func testAnyUpIsTrueWhileAtLeastOneKeyIsUp() {
        let covers = ChatCovers()

        covers.set("menu", up: true)
        XCTAssertTrue(covers.anyUp)
        covers.set("picker", up: true)
        covers.set("menu", up: false)
        XCTAssertTrue(covers.anyUp, "the picker is still up")
        covers.set("picker", up: false)
        XCTAssertFalse(covers.anyUp)
    }

    @MainActor
    func testAKeyIsOneVoteSettingItUpTwiceAndDownOnceMakesItDown() {
        let covers = ChatCovers()

        covers.set("menu", up: true)
        covers.set("menu", up: true)
        covers.set("menu", up: false)

        XCTAssertFalse(covers.anyUp)
    }

    @MainActor
    func testTakingDownAKeyThatWasNeverUpChangesNothing() {
        let covers = ChatCovers()
        covers.set("menu", up: false)
        XCTAssertFalse(covers.anyUp)

        covers.set("other", up: true)
        covers.set("menu", up: false)
        XCTAssertTrue(covers.anyUp)
    }

    // MARK: - App-level covers (presented above the chat, not by it)

    private func area(chatCover: Bool = false, appCover: Bool = false, latestButtonShown: Bool = false) -> CGRect {
        ApprovalEndVisibility.cardArea(chat: chat, latestButtonShown: latestButtonShown,
                                       coverUp: ChatCovers.coverUp(chat: chatCover, app: appCover))
    }

    func testAChatCoverOrAnAppCoverOrBothCoverTheChatAndNeitherDoesNot() {
        XCTAssertFalse(ChatCovers.coverUp(chat: false, app: false))
        XCTAssertTrue(ChatCovers.coverUp(chat: true, app: false))
        XCTAssertTrue(ChatCovers.coverUp(chat: false, app: true))
        XCTAssertTrue(ChatCovers.coverUp(chat: true, app: true))
    }

    func testAnAppLevelCoverAloneLeavesTheCardAnEmptyAreaSoTheEndIsNotVisible() {
        for shown in [true, false] {
            let covered = area(appCover: true, latestButtonShown: shown)
            XCTAssertTrue(covered.isEmpty, "shown=\(shown)")
            XCTAssertFalse(ApprovalEndVisibility.endIsVisible(marker: endMarker, textBox: box, visibleArea: covered))
        }
    }

    func testAChatLevelCoverAloneLeavesTheCardAnEmptyArea() {
        XCTAssertTrue(area(chatCover: true).isEmpty)
    }

    func testBothCoversLeaveTheCardAnEmptyArea() {
        XCTAssertTrue(area(chatCover: true, appCover: true).isEmpty)
    }

    func testWithNeitherCoverTheCardAreaIsExactlyTheRealLatestAwareArea() {
        for shown in [true, false] {
            XCTAssertEqual(area(latestButtonShown: shown),
                           ConversationScroll.cardVisibleArea(chat: chat, latestButtonShown: shown), "shown=\(shown)")
        }
    }

    func testAnAppCoverAppearingAt600msRestartsTheSecondAndOnlyAFullFreshSecondAfterItGoesReadsTheCard() {
        var gate = newGate()
        report(&gate, area: area(), at: at(0))

        report(&gate, area: area(appCover: true), at: at(600))      // e.g. the decision sheet comes up
        report(&gate, area: area(), at: at(900))                    // and goes again
        for ms in [1_000, 1_500, 1_899] {
            XCTAssertFalse(gate.isRead(digest: digest, at: at(ms)), "\(ms) ms")
        }
        XCTAssertTrue(gate.isRead(digest: digest, at: at(1_900)))
    }

    func testWithAnAppCoverUpTheCardIsNeverReadHoweverLongAndHoweverOftenGeometryIsReported() {
        var gate = newGate()
        let covered = area(appCover: true)

        for ms in stride(from: 0, through: 10_000, by: 250) {
            report(&gate, area: covered, at: at(ms))
            XCTAssertFalse(gate.isRead(digest: digest, at: at(ms)), "\(ms) ms")
        }
        XCTAssertFalse(gate.isRead(digest: digest, at: at(60_000)))
    }

    func testAnAppCoverUpBeforeTheCardAppearsMeansNotReadWhileUpAndReadOnlyAFullSecondAfterItGoes() {
        var gate = newGate()
        report(&gate, area: area(appCover: true), at: at(0))
        report(&gate, area: area(appCover: true), at: at(3_000))
        XCTAssertFalse(gate.isRead(digest: digest, at: at(3_000)))

        report(&gate, area: area(), at: at(4_000))                  // the cover goes
        XCTAssertFalse(gate.isRead(digest: digest, at: at(4_999)))
        XCTAssertTrue(gate.isRead(digest: digest, at: at(5_000)))
    }

    // MARK: - The composer (the chat's frame is the window minus the header minus the composer)

    private let window = CGRect(x: 0, y: 0, width: 390, height: 844)
    private let header: CGFloat = 100

    private func chatFrame(composerHeight: CGFloat) -> CGRect {
        CGRect(x: 0, y: header, width: window.width, height: window.height - header - composerHeight)
    }

    func testATallerComposerGivesTheCardASmallerArea() {
        let short = ApprovalEndVisibility.cardArea(chat: chatFrame(composerHeight: 60), latestButtonShown: false,
                                                   coverUp: false)
        let tall = ApprovalEndVisibility.cardArea(chat: chatFrame(composerHeight: 132), latestButtonShown: false,
                                                  coverUp: false)

        XCTAssertLessThan(tall.height, short.height)
        XCTAssertEqual(short.maxY - tall.maxY, 72, accuracy: 0.001)
    }

    func testAnEndThatWasVisibleAboveTheShortComposerIsNotVisibleOnceTheTrayMakesItTaller() {
        // The end sits 20 pt above the short composer's top edge (844 - 60 = 784).
        let marker = CGRect(x: 0, y: 764, width: 390, height: 0)
        let tallBox = CGRect(x: 0, y: 500, width: 390, height: 270)           // runs to 770
        let shortArea = ApprovalEndVisibility.cardArea(chat: chatFrame(composerHeight: 60), latestButtonShown: false,
                                                       coverUp: false)
        let tallArea = ApprovalEndVisibility.cardArea(chat: chatFrame(composerHeight: 132), latestButtonShown: false,
                                                      coverUp: false)

        XCTAssertTrue(ApprovalEndVisibility.endIsVisible(marker: marker, textBox: tallBox, visibleArea: shortArea))
        XCTAssertFalse(ApprovalEndVisibility.endIsVisible(marker: marker, textBox: tallBox, visibleArea: tallArea),
                       "that end is now under the tray")
    }

    func testTheSecondDoesNotCompleteWhenTheTrayOpensUnderTheEndMidSecond() {
        var gate = newGate()
        let marker = CGRect(x: 0, y: 764, width: 390, height: 0)
        let tallBox = CGRect(x: 0, y: 500, width: 390, height: 270)
        let shortArea = ApprovalEndVisibility.cardArea(chat: chatFrame(composerHeight: 60), latestButtonShown: false,
                                                       coverUp: false)
        let tallArea = ApprovalEndVisibility.cardArea(chat: chatFrame(composerHeight: 132), latestButtonShown: false,
                                                      coverUp: false)
        report(&gate, area: shortArea, marker: marker, box: tallBox, at: at(0))

        report(&gate, area: tallArea, marker: marker, box: tallBox, at: at(500))

        XCTAssertFalse(gate.isRead(digest: digest, at: at(1_000)))
        XCTAssertFalse(gate.isRead(digest: digest, at: at(5_000)))
    }

    // MARK: - Horizontal

    func testAMarkerBesideTheVisibleAreaOrTheTextBoxIsNotVisible() {
        let area = CGRect(x: 0, y: 100, width: 400, height: 600)
        let tb = CGRect(x: 0, y: 400, width: 400, height: 200)
        func visible(_ x: CGFloat, area a: CGRect = area, box b: CGRect = tb) -> Bool {
            ApprovalEndVisibility.endIsVisible(marker: CGRect(x: x, y: 580, width: 0, height: 0), textBox: b, visibleArea: a)
        }
        XCTAssertTrue(visible(200))
        XCTAssertFalse(visible(-50))
        XCTAssertFalse(visible(450))
        XCTAssertTrue(visible(-1))
        XCTAssertTrue(visible(401))
        XCTAssertFalse(visible(-1.5))
        XCTAssertFalse(visible(401.5))
        // Inside the box but beside the visible area, and the reverse.
        XCTAssertFalse(visible(50, area: CGRect(x: 100, y: 100, width: 300, height: 600)))
        XCTAssertFalse(visible(50, box: CGRect(x: 100, y: 400, width: 300, height: 200)))
    }
}
