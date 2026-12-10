// L5: needs UIKit's real window rendering and the system's screenshot notification name: a posted
// screenshot notification must capture the app's own window and show the offer when the Kit's rule
// allows it, and must do nothing (no capture, no picture) when it does not (a work host's list, the
// setting off). Dismiss must free the picture.

import XCTest
import UIKit
import NostromoKit
@testable import Nostromo

@MainActor
final class ScreenshotOfferCenterTests: XCTestCase {

    private var notifications: NotificationCenter!
    private var defaults: UserDefaults!
    private var window: UIWindow!

    override func setUp() async throws {
        notifications = NotificationCenter()
        let suite = "ScreenshotOfferCenterTests-\(UUID().uuidString)"
        defaults = UserDefaults(suiteName: suite)
        addTeardownBlock { UserDefaults().removePersistentDomain(forName: suite) }
        window = UIWindow(frame: CGRect(x: 0, y: 0, width: 320, height: 480))
        let controller = UIViewController()
        controller.view.backgroundColor = .systemTeal
        window.rootViewController = controller
        window.makeKeyAndVisible()
    }

    private func makeCenter(egress: [String: HostEgress] = ["studio": .personal, "kobe": .work],
                            actAvailable: Bool = true, promptUp: Bool = false) -> ScreenshotOfferCenter {
        let center = ScreenshotOfferCenter(notifications: notifications, defaults: defaults)
        center.window = { [unowned self] in self.window }
        center.windowMayOffer = { _ in true }
        center.rules = {
            ScreenshotOfferCenter.Rules(hostEgress: egress, actAvailable: actAvailable, promptUp: promptUp)
        }
        return center
    }

    private func takeScreenshot() {
        notifications.post(name: UIApplication.userDidTakeScreenshotNotification, object: nil)
    }

    /// Waits for `condition` (the picture is prepared off the main actor), up to two seconds.
    private func settle(_ condition: @MainActor () -> Bool) async {
        for _ in 0 ..< 40 where !condition() { try? await Task.sleep(for: .milliseconds(50)) }
    }

    func testAScreenshotOnAPersonalHostsListOffersTheOwnWindowAsAnAppScreen() async throws {
        let center = makeCenter()
        center.screens.set("list", screen: .list(hosts: ["studio"]))
        takeScreenshot()
        await settle { center.offers.offer.isOffered }
        let picture = try XCTUnwrap(center.offers.offer.picture, "the banner should be offered")
        XCTAssertEqual(picture.source, .appScreen)
        XCTAssertEqual(picture.mediaType, "image/jpeg")
    }

    func testAScreenshotWhileAWorkHostsListIsShownOffersNothing() async {
        let center = makeCenter()
        center.screens.set("list", screen: .list(hosts: ["studio", "kobe"]))
        takeScreenshot()
        await settle { center.offers.offer.isOffered }
        XCTAssertNil(center.offers.offer.picture)
        XCTAssertFalse(center.offers.offer.isOffered)
    }

    func testAScreenshotOnFredOffersNothingEvenWithEveryHostPersonal() async {
        let center = makeCenter(egress: ["studio": .personal])
        center.screens.set("fred", screen: .primaryTab(.fred))
        takeScreenshot()
        await settle { center.offers.offer.isOffered }
        XCTAssertFalse(center.offers.offer.isOffered)
    }

    func testTheSettingOffOffersNothing() async {
        defaults.set(false, forKey: ScreenshotOfferSetting.key)
        let center = makeCenter()
        center.screens.set("list", screen: .list(hosts: ["studio"]))
        takeScreenshot()
        await settle { center.offers.offer.isOffered }
        XCTAssertFalse(center.offers.offer.isOffered)
    }

    func testNothingIsOfferedWhileAPromptIsUp() async {
        let prompted = makeCenter(promptUp: true)
        prompted.screens.set("list", screen: .list(hosts: ["studio"]))
        takeScreenshot()
        await settle { prompted.offers.offer.isOffered }
        XCTAssertFalse(prompted.offers.offer.isOffered)
    }

    func testNothingIsOfferedBeforeAnyScreenHasBeenReported() async {
        let center = makeCenter(promptUp: false)
        takeScreenshot()
        await settle { center.offers.offer.isOffered }
        XCTAssertFalse(center.offers.offer.isOffered, "nothing says what is on screen, so it is not safe")
        XCTAssertNil(center.offers.offer.picture)
    }

    func testAWindowThatIsNotTheOneToAnswerOffersNothing() async {
        let center = makeCenter()
        center.windowMayOffer = { _ in false }
        center.screens.set("list", screen: .list(hosts: ["studio"]))
        takeScreenshot()
        await settle { center.offers.offer.isOffered }
        XCTAssertFalse(center.offers.offer.isOffered)
        XCTAssertNil(center.offers.offer.picture)
    }

    /// A notification center that counts how many times an observer is removed from it.
    private final class CountingCenter: NotificationCenter, @unchecked Sendable {
        private(set) var removals = 0
        override func removeObserver(_ observer: Any) {
            removals += 1
            super.removeObserver(observer)
        }
    }

    func testALetGoCenterStopsListeningOnTheCenterItWasGiven() {
        let counting = CountingCenter()
        var center: ScreenshotOfferCenter? = ScreenshotOfferCenter(notifications: counting, defaults: defaults)
        XCTAssertNotNil(center)
        XCTAssertEqual(counting.removals, 0, "still listening while it lives")

        center = nil

        XCTAssertEqual(counting.removals, 1, "its observer is removed from the injected center, once")
    }

    func testANoticeBannerIsTakenDownBeforeTheNextCaptureAndAFreshOfferFollows() async throws {
        let center = makeCenter()
        center.screens.set("list", screen: .list(hosts: ["studio"]))
        takeScreenshot()
        await settle { center.offers.offer.isOffered }
        center.offers.choose()
        center.offers.continueInChat(SendTarget(host: "studio", tag: "cody-1"))
        center.offers.deliver(isReady: true) { _ in .refused(.tooMany) }
        XCTAssertNotNil(center.offers.notice, "the word about a picture not added is up")
        XCTAssertTrue(center.offers.bannerUp)

        takeScreenshot()
        await settle { center.offers.notice == nil }
        XCTAssertNil(center.offers.notice, "the notice banner comes down")
        XCTAssertFalse(center.offers.offer.isOffered, "the window is not drawn until the screen has lost the banner")

        await settle { center.offers.offer.isOffered }
        XCTAssertTrue(center.offers.offer.isOffered, "a fresh offer follows")
        XCTAssertNotNil(center.offers.offer.picture)
        XCTAssertNil(center.offers.notice)
    }

    func testDismissFreesThePicture() async throws {
        let center = makeCenter()
        center.screens.set("list", screen: .list(hosts: ["studio"]))
        takeScreenshot()
        await settle { center.offers.offer.isOffered }
        XCTAssertNotNil(center.offers.offer.picture)
        center.offers.dismiss()
        XCTAssertNil(center.offers.offer.picture)
    }

    func testBackgroundingDropsAnOfferAndALateCaptureDoesNotComeBack() async {
        let center = makeCenter()
        center.screens.set("list", screen: .list(hosts: ["studio"]))
        takeScreenshot()
        center.appBackgrounded()
        await settle { center.offers.offer.isOffered }
        XCTAssertNil(center.offers.offer.picture, "a picture still being prepared must not land after backgrounding")
    }
}
