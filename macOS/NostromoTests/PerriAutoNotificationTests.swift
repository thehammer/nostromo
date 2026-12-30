import XCTest
import UserNotifications
import protocol NostromoKit.NotificationCenterLike
import enum NostromoKit.NeedsYouAuthorization

// The Mac tells the operator when Perri's auto mode changes on its own.
//
//   1. It turned itself off, it lapsed, or it is due to be kept on: one notification each time, including one that
//      happened while the app was not connected.
//   2. Nothing for what the person already knows: the first state the app sees, the same state again (also after a
//      reconnect), a new post, a person turning it off, or it being turned on.
//   3. A notification can be read on a locked screen: it never names an account, a repository or a PR.
//   4. The banner shows even while the Mother view is up.
//
// The center is a fake, so the system's is never touched. The reconfirm body names a time in this Mac's own zone,
// so its test uses a moment built in that zone, far enough off never to be "today".

private final class AutoFakeCenter: NotificationCenterLike {
    private(set) var added: [UNNotificationRequest] = []

    func authorizationStatus(completion: @escaping (NeedsYouAuthorization) -> Void) { completion(.authorized) }
    func requestAuthorization(completion: @escaping (Bool) -> Void) { completion(true) }
    func add(request: UNNotificationRequest) { added.append(request) }
    func removeDelivered(ids: [String]) {}
    func removePending(ids: [String]) {}

    var titles: [String] { added.map(\.content.title) }
    var bodies: [String] { added.map(\.content.body) }
}

private let trippedTitle = "Perri's auto mode turned itself off"
private let lapsedTitle = "Perri's auto mode lapsed"
private let reconfirmTitle = "Keep Perri's auto mode on?"

/// 2031-01-02 14:05 on this Mac's clock, and `days` later.
private func localMoment(plusDays days: Int = 0) -> Int64 {
    var calendar = Calendar(identifier: .gregorian)
    calendar.timeZone = .current
    let date = calendar.date(from: DateComponents(year: 2031, month: 1, day: 2 + days, hour: 14, minute: 5))!
    return PerriAutoGoldens.milliseconds(date)
}

final class PerriAutoNotificationTests: XCTestCase {

    private var center = AutoFakeCenter()
    private var notifier: PerriAutoNotifier!

    override func setUp() {
        super.setUp()
        center = AutoFakeCenter()
        notifier = PerriAutoNotifier(center: center)
    }

    private func see(_ name: String, _ mutate: (inout [String: Any]) -> Void = { _ in }) throws {
        notifier.observe(try PerriAutoGoldens.state(name, mutate))
        DSS.pump()
    }

    private func seeDue(dueAt days: Int = 0) throws {
        try see("reconfirm_due") {
            $0["reconfirm_due_at_ms"] = localMoment(plusDays: days - 3)
            $0["lapses_at_ms"] = localMoment(plusDays: days)
        }
    }

    // MARK: What it says

    func testEachTripIsAnnouncedWithItsReason() throws {
        let cases = [
            ("tripped_github_refused", "GitHub refused a review"),
            ("tripped_github_rate_limited", "GitHub is limiting reviews"),
            ("tripped_outcome_unknown", "a review's result is unknown: check it on GitHub"),
            ("tripped_repeated_failures", "three reviews in a row were not posted"),
        ]
        for (name, why) in cases {
            center = AutoFakeCenter()
            notifier = PerriAutoNotifier(center: center)
            try see("on")
            try see(name)
            XCTAssertEqual(center.titles, [trippedTitle], name)
            XCTAssertEqual(center.bodies, [why], name)
        }
    }

    func testEachLapseIsAnnouncedWithItsReason() throws {
        let cases = [
            ("lapsed_not_reconfirmed", "it was not kept on after 7 days"),
            ("lapsed_identity_changed", "the GitHub account changed"),
            ("lapsed_rules_changed", "Nostromo's auto-mode rules changed: look at them again"),
        ]
        for (name, why) in cases {
            center = AutoFakeCenter()
            notifier = PerriAutoNotifier(center: center)
            try see("on")
            try see(name)
            XCTAssertEqual(center.titles, [lapsedTitle], name)
            XCTAssertEqual(center.bodies, [why], name)
        }
    }

    func testBeingDueToBeKeptOnSaysWhenItWouldTurnOff() throws {
        try see("on")
        try seeDue()
        XCTAssertEqual(center.titles, [reconfirmTitle])
        XCTAssertEqual(center.bodies, ["It turns off at Jan 2, 2:05 pm unless you keep it on."])
    }

    func testItCanTripOrLapseWhileDueToBeKeptOn() throws {
        try see("reconfirm_due")
        try see("tripped_github_refused")
        XCTAssertEqual(center.titles, [trippedTitle])

        center = AutoFakeCenter()
        notifier = PerriAutoNotifier(center: center)
        try see("reconfirm_due")
        try see("lapsed_not_reconfirmed")
        XCTAssertEqual(center.titles, [lapsedTitle])
    }

    func testEveryNotificationIsMarkedAsAutoModes() throws {
        try see("on")
        try seeDue()
        try see("tripped_github_refused")
        XCTAssertEqual(center.added.count, 2, "harness")
        for request in center.added {
            XCTAssertEqual(request.content.userInfo["producer"] as? String, "perri_auto", request.content.title)
        }
    }

    func testNoNotificationNamesAnAccountARepositoryOrAPr() throws {
        try see("on")
        try seeDue()
        try see("tripped_outcome_unknown")
        try see("on") { $0["account"] = "octocat" }
        try see("lapsed_identity_changed") { $0["ended_at_ms"] = localMoment(plusDays: 9) }
        XCTAssertEqual(center.added.count, 3, "harness")
        for request in center.added {
            let content = request.content
            let everything = [content.title, content.subtitle, content.body, request.identifier,
                              content.threadIdentifier, "\(content.userInfo)"].joined(separator: "\n")
            for secret in ["octocat", "mac-b", "owner/repo", "sample-org", "#"] {
                XCTAssertFalse(everything.contains(secret), "\(secret) in \(everything)")
            }
        }
    }

    // MARK: What it does not say

    func testTheFirstStateSeenIsNeverNews() throws {
        for name in ["tripped_github_refused", "lapsed_not_reconfirmed", "reconfirm_due", "on", "off"] {
            center = AutoFakeCenter()
            notifier = PerriAutoNotifier(center: center)
            try see(name)
            try see(name)
            XCTAssertTrue(center.added.isEmpty, name)
        }
    }

    func testAnEndAlreadyAnnouncedIsNotAnnouncedAgainAfterAReconnect() throws {
        try see("on")
        try see("tripped_github_refused")
        try see("tripped_github_refused")
        // A new connection asks for the state and is told the same thing.
        try see("tripped_github_refused")
        XCTAssertEqual(center.added.count, 1)
    }

    func testSomethingThatHappenedWhileDisconnectedIsAnnouncedOnce() throws {
        try see("on")
        // The link drops here; it lapses; the next thing the app hears is the new state.
        try see("lapsed_not_reconfirmed")
        try see("lapsed_not_reconfirmed")
        XCTAssertEqual(center.titles, [lapsedTitle])
    }

    func testANewPostIsNotNews() throws {
        try see("on")
        try see("on") { $0["posts_since_armed"] = 4 }
        try see("on") {
            $0["posts_since_armed"] = 5
            $0["last_post_at_ms"] = localMoment()
        }
        XCTAssertTrue(center.added.isEmpty)
    }

    func testAPersonTurningItOffOrOnIsNotNews() throws {
        try see("on")
        try see("off_by_device")
        try see("on")
        try see("off")
        try see("on")
        XCTAssertTrue(center.added.isEmpty)
    }

    func testKeepingItOnIsNotNews() throws {
        try see("on")
        try seeDue()
        try see("on")
        XCTAssertEqual(center.titles, [reconfirmTitle])
    }

    // MARK: One per occasion

    func testASecondTripIsNewsAgain() throws {
        try see("on")
        try see("tripped_github_refused")
        try see("on")
        try see("tripped_github_refused") { $0["ended_at_ms"] = localMoment() }
        XCTAssertEqual(center.titles, [trippedTitle, trippedTitle])
    }

    func testOneEndIsAnnouncedOnceEvenIfTheStateIsSeenToComeAndGo() throws {
        try see("on")
        try see("tripped_github_refused")
        try see("on")
        try see("tripped_github_refused")
        XCTAssertEqual(center.added.count, 1)
    }

    func testEachWeekItFallsDueIsAnnouncedOnce() throws {
        try see("on")
        try seeDue()
        try see("on")
        try seeDue()
        XCTAssertEqual(center.added.count, 1, "the same due time")

        try see("on")
        try seeDue(dueAt: 7)
        XCTAssertEqual(center.titles, [reconfirmTitle, reconfirmTitle])
    }

    // MARK: The banner

    func testItsBannerShowsEvenWhileTheMotherViewIsUp() {
        let info: [AnyHashable: Any] = ["producer": "perri_auto"]
        XCTAssertTrue(NeedsYouPresentation.showsBanner(userInfo: info, cardIsVisible: { _ in true },
                                                       motherViewIsVisible: { true }))
        XCTAssertTrue(NeedsYouPresentation.showsBanner(userInfo: info, cardIsVisible: { _ in false },
                                                       motherViewIsVisible: { false }))
    }
}
