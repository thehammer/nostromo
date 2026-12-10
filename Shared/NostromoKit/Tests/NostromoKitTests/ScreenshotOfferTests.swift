// NostromoKit — ScreenshotOfferTests.swift
//
// The offer the app makes after an iOS screenshot (phone-send-screen, part 3): "Send this screen to a
// session?". What these guard: the offer lapses after 10 s and the picture is released (not just
// hidden); choosing holds it; a second screenshot replaces it; backgrounding and dismissing drop it;
// a hand-off keeps the picture only until the chat's tray takes it, exactly once, and a chat that is
// not ready in 8 s or refuses it leaves a notice in ActCopy's words. Time is injected: a clock the
// test moves and a scheduler whose timers the test fires by hand.

import XCTest
@testable import NostromoKit

@MainActor
final class ScreenshotOfferTests: XCTestCase {

    private final class Timers {
        struct Timer { let delay: TimeInterval; let work: @MainActor () -> Void; var cancelled = false }
        var items: [Timer] = []
        var now = Date(timeIntervalSince1970: 1_800_000_000)

        func schedule(_ delay: TimeInterval, _ work: @escaping @MainActor () -> Void) -> () -> Void {
            items.append(Timer(delay: delay, work: work))
            let index = items.count - 1
            return { [weak self] in self?.items[index].cancelled = true }
        }

        /// Fires every timer that was not cancelled and has `delay`.
        @MainActor func fireLive(delay: TimeInterval) {
            for item in items where !item.cancelled && item.delay == delay { item.work() }
        }

        /// Fires every timer, even a cancelled one: a stray late firing must do no harm.
        @MainActor func fireAll() { for item in items { item.work() } }

        func live(delay: TimeInterval) -> Int { items.filter { !$0.cancelled && $0.delay == delay }.count }
    }

    private func makeStore() -> (ScreenshotOfferStore, Timers) {
        let timers = Timers()
        let store = ScreenshotOfferStore(now: { timers.now }, schedule: { timers.schedule($0, $1) })
        return (store, timers)
    }

    private func screen(_ fill: UInt8 = 1) -> PreparedImage {
        ImageFixtures.prepared(bytes: 64, fill: fill, source: .appScreen)
    }

    private let studio = SendTarget(host: "studio", tag: "cody-1")

    // MARK: - The state machine on its own

    func testAFreshScreenshotIsOfferedWithItsPicture() {
        var offer = ScreenshotOffer()
        let t0 = Date(timeIntervalSince1970: 0)
        offer.screenshotTaken(screen(), at: t0)
        XCTAssertTrue(offer.isOffered)
        XCTAssertNotNil(offer.picture)
    }

    func testAnOfferLapsAfterTenSecondsAndReleasesThePicture() {
        var offer = ScreenshotOffer()
        let t0 = Date(timeIntervalSince1970: 0)
        offer.screenshotTaken(screen(), at: t0)

        offer.tick(now: t0.addingTimeInterval(9.9))
        XCTAssertNotNil(offer.picture, "still on offer just before ten seconds")

        offer.tick(now: t0.addingTimeInterval(10))
        XCTAssertNil(offer.picture)
        XCTAssertFalse(offer.isOffered)
    }

    func testChoosingHoldsThePictureHoweverMuchTimePasses() {
        var offer = ScreenshotOffer()
        let t0 = Date(timeIntervalSince1970: 0)
        offer.screenshotTaken(screen(), at: t0)
        offer.choose()
        offer.tick(now: t0.addingTimeInterval(600))
        XCTAssertTrue(offer.isChoosing)
        XCTAssertNotNil(offer.picture)
    }

    func testASecondScreenshotReplacesThePictureOnOffer() {
        var offer = ScreenshotOffer()
        let t0 = Date(timeIntervalSince1970: 0)
        offer.screenshotTaken(screen(1), at: t0)
        offer.screenshotTaken(screen(2), at: t0.addingTimeInterval(3))
        XCTAssertEqual(offer.picture?.data, screen(2).data)
    }

    func testBackgroundingDropsAnOfferAndAChoice() {
        var offered = ScreenshotOffer()
        offered.screenshotTaken(screen(), at: Date())
        offered.backgrounded()
        XCTAssertNil(offered.picture)

        var choosing = ScreenshotOffer()
        choosing.screenshotTaken(screen(), at: Date())
        choosing.choose()
        choosing.backgrounded()
        XCTAssertNil(choosing.picture)
    }

    func testDismissDropsThePictureFromTheBannerAndFromTheSheet() {
        var offered = ScreenshotOffer()
        offered.screenshotTaken(screen(), at: Date())
        offered.dismiss()
        XCTAssertNil(offered.picture)

        var choosing = ScreenshotOffer()
        choosing.screenshotTaken(screen(), at: Date())
        choosing.choose()
        choosing.dismiss()
        XCTAssertNil(choosing.picture)
    }

    func testHandingOffGivesThePictureToTheCallerAndKeepsNone() {
        var offer = ScreenshotOffer()
        offer.screenshotTaken(screen(7), at: Date())
        offer.choose()
        let handed = offer.handOff(host: "studio", tag: "cody-1")
        XCTAssertEqual(handed?.data, screen(7).data)
        XCTAssertNil(offer.picture)
    }

    // MARK: - The store: the ten-second timer

    func testTheOfferExpiresByItselfAfterTenSecondsAndThePictureIsReleased() {
        let (store, timers) = makeStore()
        store.screenshotTaken(screen())
        XCTAssertEqual(timers.live(delay: 10), 1, "a ten second expiry is scheduled")

        timers.now = timers.now.addingTimeInterval(10)
        timers.fireLive(delay: 10)

        XCTAssertNil(store.offer.picture)
        XCTAssertFalse(store.offer.isOffered)
    }

    func testChoosingStopsTheExpiry() {
        let (store, timers) = makeStore()
        store.screenshotTaken(screen())
        store.choose()

        timers.now = timers.now.addingTimeInterval(60)
        timers.fireAll()

        XCTAssertTrue(store.offer.isChoosing)
        XCTAssertNotNil(store.offer.picture)
    }

    func testASecondScreenshotReplacesThePictureAndRestartsTheTenSeconds() {
        let (store, timers) = makeStore()
        store.screenshotTaken(screen(1))
        timers.now = timers.now.addingTimeInterval(6)
        store.screenshotTaken(screen(2))
        XCTAssertEqual(store.offer.picture?.data, screen(2).data)

        timers.now = timers.now.addingTimeInterval(4)   // ten seconds after the first, four after the second
        timers.fireAll()
        XCTAssertNotNil(store.offer.picture, "the new screenshot has its own ten seconds")

        timers.now = timers.now.addingTimeInterval(6)
        timers.fireAll()
        XCTAssertNil(store.offer.picture)
    }

    func testBackgroundingDropsTheOfferAndTheChoice() {
        let (offered, _) = makeStore()
        offered.screenshotTaken(screen())
        offered.appBackgrounded()
        XCTAssertNil(offered.offer.picture)

        let (choosing, _) = makeStore()
        choosing.screenshotTaken(screen())
        choosing.choose()
        choosing.appBackgrounded()
        XCTAssertNil(choosing.offer.picture)
    }

    func testDismissDropsThePicture() {
        let (store, _) = makeStore()
        store.screenshotTaken(screen())
        store.dismiss()
        XCTAssertNil(store.offer.picture)
    }

    // MARK: - The store: hand-off and delivery

    private func handOff(_ store: ScreenshotOfferStore, picture: PreparedImage? = nil) {
        store.screenshotTaken(picture ?? screen())
        store.choose()
        store.continueInChat(studio)
    }

    func testContinuingInChatMovesThePictureOutOfTheOfferAndNamesTheChatToWatch() {
        let (store, _) = makeStore()
        handOff(store)
        XCTAssertNil(store.offer.picture)
        XCTAssertEqual(store.pendingTarget, studio)
    }

    func testAChatThatIsNotReadyDoesNotGetThePictureYetAndItWaits() {
        let (store, _) = makeStore()
        handOff(store)
        var calls = 0

        let done = store.deliver(isReady: false) { _ in calls += 1; return .attached }

        XCTAssertFalse(done)
        XCTAssertEqual(calls, 0)
        XCTAssertEqual(store.pendingTarget, studio, "the picture still waits")
    }

    func testAReadyChatGetsThePictureExactlyOnceMarkedAsTheAppScreen() {
        let (store, timers) = makeStore()
        handOff(store, picture: screen(9))
        var received: [PreparedImage] = []

        let first = store.deliver(isReady: true) { received.append($0); return .attached }
        let second = store.deliver(isReady: true) { received.append($0); return .attached }

        XCTAssertTrue(first)
        XCTAssertFalse(second)
        XCTAssertEqual(received.count, 1)
        XCTAssertEqual(received.first?.source, .appScreen)
        XCTAssertEqual(received.first?.data, screen(9).data)
        XCTAssertNil(store.pendingTarget)
        XCTAssertNil(store.notice)

        timers.fireAll()   // the patience timer must not fire a notice after a delivery
        XCTAssertNil(store.notice)
    }

    func testAChatThatIsNotReadyWithinEightSecondsGivesUpWithANoticeAndDropsThePicture() {
        let (store, timers) = makeStore()
        handOff(store)
        XCTAssertEqual(timers.live(delay: 8), 1, "an eight second patience is scheduled")

        timers.fireLive(delay: 8)

        XCTAssertEqual(store.notice, ActCopy.pictureNotAdded)
        XCTAssertNil(store.pendingTarget)
        var calls = 0
        _ = store.deliver(isReady: true) { _ in calls += 1; return .attached }
        XCTAssertEqual(calls, 0, "the picture is gone")
    }

    func testARefusedPictureLeavesANoticeInActCopysWords() {
        for refusal in [TrayRefusal.tooMany, .tooLargeTogether] {
            let (store, _) = makeStore()
            handOff(store)
            let done = store.deliver(isReady: true) { _ in .refused(refusal) }
            XCTAssertTrue(done, "the picture has left the store whatever came of it")
            XCTAssertEqual(store.notice, ActCopy.text(for: refusal))
            XCTAssertNil(store.pendingTarget)
        }
    }

    func testATrayOnAHostOrPrimaryTooOldForPicturesSaysSoInsteadOfTheGenericNotice() {
        for why in [HostedChatActions.AttachAvailability.hostTooOld, .primaryTooOld] {
            let (store, _) = makeStore()
            handOff(store)
            let done = store.deliver(isReady: true) { _ in .unavailable(why) }
            XCTAssertTrue(done)
            XCTAssertEqual(store.notice, ActCopy.hostTakesNoPictures, "\(why)")
            XCTAssertNil(store.pendingTarget)
        }
    }

    func testAnyOtherUnavailableTrayLeavesTheNotAddedNotice() {
        for why in [HostedChatActions.AttachAvailability.sendUnavailable(.notCurrent), .sendUnavailable(.focusClosed),
                    .sendUnavailable(.watch)] {
            let (store, _) = makeStore()
            handOff(store)
            let done = store.deliver(isReady: true) { _ in .unavailable(why) }
            XCTAssertTrue(done)
            XCTAssertEqual(store.notice, ActCopy.pictureNotAdded, "\(why)")
            XCTAssertNil(store.pendingTarget)
        }
    }

    func testAnAttachedPictureLeavesNoNoticeEvenAfterAnEarlierOne() {
        let (store, _) = makeStore()
        handOff(store)
        _ = store.deliver(isReady: true) { _ in .refused(.tooMany) }
        XCTAssertNotNil(store.notice)

        handOff(store)
        _ = store.deliver(isReady: true) { _ in .attached }
        XCTAssertNil(store.notice)
    }

    func testANoticeCanBeCleared() {
        let (store, _) = makeStore()
        handOff(store)
        _ = store.deliver(isReady: true) { _ in .refused(.tooMany) }
        store.clearNotice()
        XCTAssertNil(store.notice)
    }

    func testBackgroundingWhileTheChatOpensDropsThePictureOnItsWay() {
        let (store, _) = makeStore()
        handOff(store)
        store.appBackgrounded()
        XCTAssertNil(store.pendingTarget)
        var calls = 0
        _ = store.deliver(isReady: true) { _ in calls += 1; return .attached }
        XCTAssertEqual(calls, 0)
    }

    func testANewScreenshotWhileOneWaitsForAChatReplacesIt() {
        let (store, _) = makeStore()
        handOff(store, picture: screen(1))
        store.screenshotTaken(screen(2))
        XCTAssertNil(store.pendingTarget)
        var calls = 0
        _ = store.deliver(isReady: true) { _ in calls += 1; return .attached }
        XCTAssertEqual(calls, 0, "the older picture no longer goes to the chat")
        XCTAssertEqual(store.offer.picture?.data, screen(2).data)
    }

    // MARK: - Dismiss, and what it must not take

    func testDismissAfterContinueDoesNotDropThePictureOnItsWayToAChat() {
        // SwiftUI may report the sheet closing (after Continue) as a dismissal: that must not take the picture.
        let (store, timers) = makeStore()
        handOff(store, picture: screen(5))

        store.dismiss()

        XCTAssertEqual(store.pendingTarget, studio, "the picture still waits for its chat")
        XCTAssertEqual(timers.live(delay: 8), 1, "its patience is still running")
        var received: [PreparedImage] = []
        let done = store.deliver(isReady: true) { received.append($0); return .attached }
        XCTAssertTrue(done)
        XCTAssertEqual(received.count, 1, "attached exactly once")
        XCTAssertEqual(received.first?.data, screen(5).data)
        XCTAssertNil(store.notice)
        XCTAssertNil(store.pendingTarget)
    }

    func testDismissAfterContinueStillLetsThePatienceGiveUpWithANotice() {
        let (store, timers) = makeStore()
        handOff(store)
        store.dismiss()
        timers.fireLive(delay: 8)
        XCTAssertEqual(store.notice, ActCopy.pictureNotAdded)
        XCTAssertNil(store.pendingTarget)
    }

    func testDismissWhileChoosingDropsThePictureAndNamesNoChat() {
        let (store, _) = makeStore()
        store.screenshotTaken(screen())
        store.choose()
        store.dismiss()
        XCTAssertNil(store.offer.picture)
        XCTAssertNil(store.pendingTarget)
    }

    func testDismissClearsANoticeWhenNoPictureIsOnItsWay() {
        let (store, _) = makeStore()
        handOff(store)
        _ = store.deliver(isReady: true) { _ in .refused(.tooMany) }
        XCTAssertNotNil(store.notice)

        store.dismiss()

        XCTAssertNil(store.notice)
    }

    // MARK: - Is a banner up

    func testABannerIsUpForAnOfferAndForANoticeAndForNothingElse() {
        let (store, _) = makeStore()
        XCTAssertFalse(store.bannerUp, "idle")

        store.screenshotTaken(screen())
        XCTAssertTrue(store.bannerUp, "offered")

        store.choose()
        XCTAssertFalse(store.bannerUp, "choosing (the sheet is up, not the banner)")

        store.dismiss()
        XCTAssertFalse(store.bannerUp, "dismissed")

        handOff(store)
        XCTAssertFalse(store.bannerUp, "a picture on its way to a chat shows no banner")
        _ = store.deliver(isReady: true) { _ in .refused(.tooMany) }
        XCTAssertTrue(store.bannerUp, "a notice is a banner")

        store.dismiss()
        XCTAssertFalse(store.bannerUp, "the notice taken down")
    }

    func testAClearedNoticeIsNoLongerABanner() {
        let (store, _) = makeStore()
        handOff(store)
        _ = store.deliver(isReady: true) { _ in .refused(.tooMany) }
        store.clearNotice()
        XCTAssertFalse(store.bannerUp)
    }

    // MARK: - Delivery by the chat's attach availability

    func testAnOkChatGetsThePictureExactlyOnce() {
        let (store, _) = makeStore()
        handOff(store, picture: screen(3))
        var received: [PreparedImage] = []

        let first = store.deliver(availability: .ok) { received.append($0); return .attached }
        let second = store.deliver(availability: .ok) { received.append($0); return .attached }

        XCTAssertTrue(first)
        XCTAssertFalse(second)
        XCTAssertEqual(received.count, 1)
        XCTAssertEqual(received.first?.data, screen(3).data)
        XCTAssertNil(store.notice)
        XCTAssertNil(store.pendingTarget)
    }

    func testAPrimaryTooOldForPicturesRefusesAtOnceWithTheHostTakesNoPicturesNotice() {
        let (store, timers) = makeStore()
        handOff(store)
        var calls = 0

        let done = store.deliver(availability: .primaryTooOld) { _ in calls += 1; return .attached }

        XCTAssertTrue(done, "said at once, not after the eight seconds")
        XCTAssertEqual(store.notice, ActCopy.hostTakesNoPictures)
        XCTAssertNil(store.pendingTarget)
        XCTAssertEqual(calls, 0, "the picture is not offered to a tray that cannot take it")

        timers.fireAll()   // the patience timer must not replace the notice
        XCTAssertEqual(store.notice, ActCopy.hostTakesNoPictures)
    }

    func testAHostThatListsNoPicturesIsGivenTwoSecondsToBeHeardBeforeItIsRefused() {
        let (store, timers) = makeStore()
        handOff(store)
        var calls = 0

        let atFirst = store.deliver(availability: .hostTooOld) { _ in calls += 1; return .attached }
        XCTAssertFalse(atFirst, "a chat just opened answers this way until its host's gate arrives")
        XCTAssertNil(store.notice)
        XCTAssertEqual(store.pendingTarget, studio, "the picture still waits")

        timers.now = timers.now.addingTimeInterval(ScreenshotOfferStore.hostGateGrace - 0.1)
        let nearly = store.deliver(availability: .hostTooOld) { _ in calls += 1; return .attached }
        XCTAssertFalse(nearly)
        XCTAssertNil(store.notice)
        XCTAssertEqual(store.pendingTarget, studio)

        timers.now = timers.now.addingTimeInterval(0.1)
        let atLast = store.deliver(availability: .hostTooOld) { _ in calls += 1; return .attached }

        XCTAssertTrue(atLast)
        XCTAssertEqual(store.notice, ActCopy.hostTakesNoPictures)
        XCTAssertNil(store.pendingTarget, "the picture is dropped")
        XCTAssertEqual(calls, 0, "the tray was never offered the picture")
    }

    func testAHostThatThenListsPicturesGetsTheWaitingPicture() {
        let (store, timers) = makeStore()
        handOff(store, picture: screen(4))
        _ = store.deliver(availability: .hostTooOld) { _ in .attached }
        timers.now = timers.now.addingTimeInterval(1.5)
        var received: [PreparedImage] = []

        let done = store.deliver(availability: .ok) { received.append($0); return .attached }

        XCTAssertTrue(done)
        XCTAssertEqual(received.first?.data, screen(4).data)
        XCTAssertNil(store.notice)
    }

    func testTheHostGateGraceStartsOverAfterTheChatHearsSomethingElse() {
        let (store, timers) = makeStore()
        handOff(store)
        func hostTooOld() -> Bool { store.deliver(availability: .hostTooOld) { _ in .attached } }

        XCTAssertFalse(hostTooOld())                                              // t = 0, the grace starts
        timers.now = timers.now.addingTimeInterval(1.5)
        let waiting = store.deliver(availability: .sendUnavailable(.notCurrent)) { _ in .attached }
        XCTAssertFalse(waiting)                                                   // t = 1.5, heard otherwise

        timers.now = timers.now.addingTimeInterval(1)                             // t = 2.5: over 2 s since the first
        XCTAssertFalse(hostTooOld(), "a fresh grace has begun, the first one no longer counts")
        XCTAssertNil(store.notice)

        timers.now = timers.now.addingTimeInterval(1.9)                           // 1.9 s into the fresh grace
        XCTAssertFalse(hostTooOld())

        timers.now = timers.now.addingTimeInterval(0.1)                           // 2.0 s into it
        XCTAssertTrue(hostTooOld())
        XCTAssertEqual(store.notice, ActCopy.hostTakesNoPictures)
    }

    func testAChatThatIsNotCurrentYetWaitsWithoutANotice() {
        let (store, _) = makeStore()
        handOff(store)
        var calls = 0

        let done = store.deliver(availability: .sendUnavailable(.notCurrent)) { _ in calls += 1; return .attached }

        XCTAssertFalse(done)
        XCTAssertEqual(calls, 0)
        XCTAssertNil(store.notice)
        XCTAssertEqual(store.pendingTarget, studio)
    }

    func testAChatWhoseSendingIsFinallyUnavailableIsAskedAndItsAnswerIsTheNotice() {
        let (store, _) = makeStore()
        handOff(store)
        var calls = 0

        let done = store.deliver(availability: .sendUnavailable(.focusClosed)) { _ in
            calls += 1
            return .unavailable(.sendUnavailable(.focusClosed))
        }

        XCTAssertTrue(done)
        XCTAssertEqual(calls, 1)
        XCTAssertEqual(store.notice, ActCopy.pictureNotAdded)
        XCTAssertNil(store.pendingTarget)
    }

    func testNothingIsDeliveredByAvailabilityWhenNoPictureIsOnItsWay() {
        let (store, _) = makeStore()
        var calls = 0
        for availability in [HostedChatActions.AttachAvailability.ok, .primaryTooOld, .hostTooOld,
                             .sendUnavailable(.notCurrent)] {
            let done = store.deliver(availability: availability) { _ in calls += 1; return .attached }
            XCTAssertFalse(done)
        }
        XCTAssertEqual(calls, 0)
        XCTAssertNil(store.notice)
    }

    // MARK: - The setting

    func testTheSettingIsOnUnlessTheOperatorTurnedItOff() throws {
        let suite = "ScreenshotOfferTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }

        XCTAssertTrue(ScreenshotOfferSetting.isOn(defaults), "on by default")
        defaults.set(false, forKey: ScreenshotOfferSetting.key)
        XCTAssertFalse(ScreenshotOfferSetting.isOn(defaults))
        defaults.set(true, forKey: ScreenshotOfferSetting.key)
        XCTAssertTrue(ScreenshotOfferSetting.isOn(defaults))
    }
}
