// NostromoKit — SendChooserTests.swift
//
// What the "Send this screen" chooser shows: loading while the lists are asked for, the chat he was in
// first and preselected (even before the lists hold it), a work host's chat or a built-in never, and
// one plain reason when it is truly empty. Plus: opening the chooser asks for the lists once.

import XCTest
@testable import NostromoKit

@MainActor
final class SendChooserTests: XCTestCase {

    private func host(_ name: String, _ egress: HostEgress = .personal, connected: Bool = true) -> HostEntry {
        HostEntry(name: name, egress: egress, isPrimary: false, connected: connected, lastSeen: nil)
    }

    private func dest(_ host: String, _ tag: String) -> SendDestination {
        SendDestination(host: host, tag: tag, label: tag)
    }

    private let studio1 = SendTarget(host: "studio", tag: "cody-1")
    private let primary = HostEntry(name: "Sendai", egress: .personal, isPrimary: true, connected: true, lastSeen: nil)

    private func onScreen(_ shown: SendTarget? = SendTarget(host: "studio", tag: "cody-1"), host h: HostEntry? = nil,
                          builtIn: Bool = false, canAct: Bool = true, images: Bool = true,
                          attach: HostedChatActions.AttachAvailability = .ok) -> SendDestination? {
        SendChooser.onScreenChat(shown: shown, label: "Cody", isBuiltIn: builtIn,
                                 host: h ?? host("studio"), canAct: canAct, primaryServesImages: images,
                                 attach: attach)
    }

    private func state(listed: [SendDestination] = [], onScreen: SendDestination? = nil, lastSent: SendTarget? = nil,
                       refreshing: Bool = false,
                       reason: SendChooserEmptyReason = .noSessionRunning) -> SendChooserState {
        SendChooser.state(listed: listed, onScreen: onScreen, lastSent: lastSent, refreshing: refreshing, reason: reason)
    }

    // MARK: - Loading, then rows, then the reason

    func testEmptyWhileARefreshIsPendingIsLoadingNotTheGenericSentence() {
        XCTAssertEqual(state(refreshing: true), .loading)
    }

    func testRowsArrivingFillTheListInPlace() {
        let a = dest("studio", "a")
        XCTAssertEqual(state(refreshing: true), .loading)
        XCTAssertEqual(state(listed: [a], refreshing: true), .destinations([a], preselected: nil))
    }

    func testStillEmptyAfterTheBoundSaysWhy() {
        XCTAssertEqual(state(refreshing: false), .empty(.noSessionRunning))
        XCTAssertEqual(SendChooser.loadingBound, 3)
    }

    func testAKnownReasonIsNotHiddenBehindLoading() {
        XCTAssertEqual(state(refreshing: true, reason: .sendingLocked), .empty(.sendingLocked))
    }

    // MARK: - The chat he is in

    func testTheOnScreenChatIsFirstAndPreselectedWithoutTheLists() {
        let chat = onScreen()
        XCTAssertEqual(chat?.target, studio1)
        XCTAssertEqual(state(onScreen: chat, refreshing: true), .destinations([chat!], preselected: chat))
    }

    func testTheOnScreenChatLeadsTheListedOnesAndIsNotDuplicated() {
        let chat = onScreen()
        let other = dest("tokyo", "t"), same = dest("studio", "cody-1"), last = dest("studio", "z")
        guard case .destinations(let all, let pre) = state(listed: [last, same, other], onScreen: chat,
                                                          lastSent: SendTarget(host: "studio", tag: "z")) else {
            return XCTFail("expected rows")
        }
        XCTAssertEqual(all.map(\.tag), ["cody-1", "z", "t"])
        XCTAssertEqual(pre?.target, studio1)
    }

    func testWithoutAnOnScreenChatLastSentIsPreselectedAndOrderIsKept() {
        let a = dest("studio", "a"), b = dest("tokyo", "b")
        XCTAssertEqual(state(listed: [b, a], lastSent: a.target), .destinations([b, a], preselected: a))
    }

    func testAWorkHostChatIsNotOffered() {
        XCTAssertNil(onScreen(host: host("studio", .work)))
    }

    func testABuiltInOrThePrimaryOrADisconnectedHostIsNotOffered() {
        XCTAssertNil(onScreen(builtIn: true))
        XCTAssertNil(onScreen(host: primary))
        XCTAssertNil(onScreen(host: host("studio", connected: false)))
    }

    func testTheOnScreenChatFollowsThePictureRuleAndGates() {
        XCTAssertNil(onScreen(attach: .hostTooOld))
        XCTAssertNil(onScreen(attach: .primaryTooOld))
        XCTAssertNil(onScreen(attach: .sendUnavailable(.notCurrent)))
        XCTAssertNil(onScreen(canAct: false))
        XCTAssertNil(onScreen(images: false))
        XCTAssertNil(onScreen(nil))
        XCTAssertNil(onScreen(host: host("tokyo")))
    }

    // MARK: - Each reason, and precedence

    func testEachEmptyReason() {
        let personal = [primary, host("studio")]
        XCTAssertEqual(SendChooser.emptyReason(canAct: false, primaryServesImages: true, hosts: personal), .sendingLocked)
        XCTAssertEqual(SendChooser.emptyReason(canAct: true, primaryServesImages: true, hosts: [primary, host("k", .work)]),
                       .noPersonalMac)
        XCTAssertEqual(SendChooser.emptyReason(canAct: true, primaryServesImages: true,
                                               hosts: [primary, host("studio", connected: false)]), .noPersonalMac)
        XCTAssertEqual(SendChooser.emptyReason(canAct: true, primaryServesImages: false, hosts: personal),
                       .primaryTakesNoPictures)
        XCTAssertEqual(SendChooser.emptyReason(canAct: true, primaryServesImages: true, hosts: personal),
                       .noSessionRunning)
    }

    func testPrecedenceLockedThenNoMacThenPrimaryThenNoSession() {
        XCTAssertEqual(SendChooser.emptyReason(canAct: false, primaryServesImages: false, hosts: []), .sendingLocked)
        XCTAssertEqual(SendChooser.emptyReason(canAct: true, primaryServesImages: false, hosts: [primary]), .noPersonalMac)
    }

    func testTheReasonsHaveDistinctPlainWords() {
        let all: [SendChooserEmptyReason] = [.sendingLocked, .noPersonalMac, .primaryTakesNoPictures, .noSessionRunning]
        XCTAssertEqual(Set(all.map(\.words)).count, 4)
        XCTAssertEqual(SendChooserEmptyReason.sendingLocked.words, "Unlock sending first.")
    }

    // MARK: - Not stated before its facts are in (settling)

    private func settlingState(refreshing: Bool, settling: Bool, reason: SendChooserEmptyReason) -> SendChooserState {
        SendChooser.state(listed: [], onScreen: nil, lastSent: nil, refreshing: refreshing, settling: settling, reason: reason)
    }

    func testNoPersonalMacAndNoPicturesWaitWhileTheHandshakeOrHostListIsSettling() {
        XCTAssertEqual(settlingState(refreshing: true, settling: true, reason: .noPersonalMac), .loading)
        XCTAssertEqual(settlingState(refreshing: true, settling: true, reason: .primaryTakesNoPictures), .loading)
    }

    func testNoPersonalMacAndNoPicturesAreStatedWhenNothingIsSettling() {
        XCTAssertEqual(settlingState(refreshing: true, settling: false, reason: .noPersonalMac), .empty(.noPersonalMac))
        XCTAssertEqual(settlingState(refreshing: true, settling: false, reason: .primaryTakesNoPictures),
                       .empty(.primaryTakesNoPictures))
    }

    func testOnceTheBoundHasPassedTheReasonIsStatedEvenWhileSettling() {
        XCTAssertEqual(settlingState(refreshing: false, settling: true, reason: .noPersonalMac), .empty(.noPersonalMac))
        XCTAssertEqual(settlingState(refreshing: false, settling: true, reason: .primaryTakesNoPictures),
                       .empty(.primaryTakesNoPictures))
    }

    func testSendingLockedIsNeverHiddenBySettling() {
        XCTAssertEqual(settlingState(refreshing: true, settling: true, reason: .sendingLocked), .empty(.sendingLocked))
    }

    func testRowsAreShownWhileSettling() {
        let a = dest("studio", "a")
        XCTAssertEqual(SendChooser.state(listed: [a], onScreen: nil, lastSent: nil, refreshing: true, settling: true,
                                         reason: .noPersonalMac),
                       .destinations([a], preselected: nil))
    }

    func testTheNoSessionReasonStillWaitsOnTheListsWhetherOrNotSettling() {
        XCTAssertEqual(settlingState(refreshing: true, settling: false, reason: .noSessionRunning), .loading)
        XCTAssertEqual(settlingState(refreshing: true, settling: true, reason: .noSessionRunning), .loading)
    }

    func testTheFactsAreNotInWhileConnectingOrBeforeTheHostListArrives() {
        XCTAssertTrue(SendChooser.isSettling(connection: .connecting, hostListReceived: true))
        XCTAssertTrue(SendChooser.isSettling(connection: .connecting, hostListReceived: false))
        XCTAssertTrue(SendChooser.isSettling(connection: .connected, hostListReceived: false))
        XCTAssertFalse(SendChooser.isSettling(connection: .connected, hostListReceived: true))
    }

    // MARK: - The selection after the list changes under it

    func testASelectionStillListedIsKept() {
        let a = dest("studio", "a"), b = dest("tokyo", "b")
        let state = SendChooserState.destinations([a, b], preselected: a)
        XCTAssertEqual(SendChooser.reconciledSelection(b.id, in: state), b.id)
    }

    func testASelectionThatLeftTheListFallsToTheDefaultPick() {
        let a = dest("studio", "a"), b = dest("tokyo", "b")
        XCTAssertEqual(SendChooser.reconciledSelection(b.id, in: .destinations([a], preselected: a)), a.id)
    }

    func testNoSelectionTakesTheDefaultPick() {
        let a = dest("studio", "a")
        XCTAssertEqual(SendChooser.reconciledSelection(nil, in: .destinations([a], preselected: a)), a.id)
    }

    func testASelectionThatLeftWithNoDefaultPickIsNilSoContinueStaysOff() {
        let a = dest("studio", "a"), b = dest("tokyo", "b")
        XCTAssertNil(SendChooser.reconciledSelection("gone|x", in: .destinations([a, b], preselected: nil)))
    }

    func testThereIsNoSelectionWhenLoadingOrEmpty() {
        let a = dest("studio", "a")
        XCTAssertNil(SendChooser.reconciledSelection(a.id, in: .loading))
        XCTAssertNil(SendChooser.reconciledSelection(a.id, in: .empty(.noSessionRunning)))
        XCTAssertNil(SendChooser.reconciledSelection(nil, in: .empty(.noPersonalMac)))
    }

    // MARK: - A new screenshot forgets the chat of the last one

    func testAScreenshotTakenOutsideAChatDoesNotKeepTheLastOnesChat() {
        let store = ScreenshotOfferStore(schedule: { _, _ in {} })
        store.screenshotTaken(picture(), shownChat: studio1)
        XCTAssertEqual(store.shownChat, studio1, "sanity")

        store.screenshotTaken(picture(), shownChat: nil)

        XCTAssertNil(store.shownChat)
    }

    // MARK: - Opening the chooser refreshes once

    private func picture() -> PreparedImage { ImageFixtures.prepared(bytes: 64, source: .appScreen) }

    func testChoosingAsksForTheListsExactlyOnceAndDoesNotRepresent() {
        let store = ScreenshotOfferStore(schedule: { _, _ in {} })
        var asked = 0
        store.refreshLists = { asked += 1 }
        store.screenshotTaken(picture(), shownChat: studio1)
        let afterBanner = asked
        store.choose()
        XCTAssertEqual(asked, afterBanner + 1)
        store.choose()   // a second tap, or a list change: nothing more asked
        XCTAssertEqual(asked, afterBanner + 1)
        XCTAssertTrue(store.offer.isChoosing)
        XCTAssertEqual(store.shownChat, studio1)
    }

    func testTheShownChatLivesOnlyWithThePicture() {
        let store = ScreenshotOfferStore(schedule: { _, _ in {} })
        store.screenshotTaken(picture(), shownChat: studio1)
        XCTAssertEqual(store.shownChat, studio1)
        store.dismiss()
        XCTAssertNil(store.shownChat)
    }
}
