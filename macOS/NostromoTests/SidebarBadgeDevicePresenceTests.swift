import XCTest

// "iPhone can send here" on a focus in the sidebar (M5-4): a focus that has an accepted device attached
// carries that text as its badge detail; when the device goes, so does the text. Display only.

final class SidebarBadgeDevicePresenceTests: XCTestCase {

    func testAFocusWithADeviceAttachedShowsThatTextAsItsBadgeDetail() {
        var model = SidebarBadgeModel()
        model.setDevicePresence(["cody-1": "iPhone can send here"])
        XCTAssertEqual(model.badge(for: "cody-1")?.detail, "iPhone can send here")
        XCTAssertEqual(model.badge(for: "cody-1")?.accessibilityLabel, "iPhone can send here")
        XCTAssertNil(model.badge(for: "teri-1"))
    }

    func testTheBadgeGoesWhenTheFocusIsRemovedFromTheMap() {
        var model = SidebarBadgeModel()
        model.setDevicePresence(["cody-1": "iPhone can send here", "teri-1": "iPad can send here"])
        model.setDevicePresence(["teri-1": "iPad can send here"])
        XCTAssertNil(model.badge(for: "cody-1"))
        XCTAssertEqual(model.badge(for: "teri-1")?.detail, "iPad can send here")
    }

    func testAnEmptyMapClearsEveryDeviceBadge() {
        var model = SidebarBadgeModel()
        model.setDevicePresence(["cody-1": "iPhone can send here"])
        model.setDevicePresence([:])
        XCTAssertNil(model.badge(for: "cody-1"))
    }

    func testTheTextFollowsTheDevicesThatAreAttached() {
        var model = SidebarBadgeModel()
        model.setDevicePresence(["cody-1": "iPhone can send here"])
        model.setDevicePresence(["cody-1": "iPhone, iPad can send here"])
        XCTAssertEqual(model.badge(for: "cody-1")?.detail, "iPhone, iPad can send here")
    }

    func testDevicePresenceLeavesAnotherSourcesBadgeAlone() {
        var model = SidebarBadgeModel()
        model.setNeedsYou(NeedsYouCounts(blocking: ["cody-1": 2], waiting: [:]))
        model.setDevicePresence(["cody-1": "iPhone can send here"])
        model.setDevicePresence([:])
        XCTAssertEqual(model.badge(for: "cody-1")?.blocking, 2, "the approvals pill is not the presence source's to clear")
    }
}

// The presence is a property of the focus's projected badge, whichever source's badge is the primary one.

final class FocusBadgeDevicePresenceProjectionTests: XCTestCase {

    func testTheSidebarModelProjectsThePresenceTextOntoTheFocusBadge() {
        var model = SidebarBadgeModel()
        model.setDevicePresence(["cody-1": "iPhone can send here"])
        XCTAssertEqual(model.badge(for: "cody-1")?.devicePresence, "iPhone can send here")
        XCTAssertNil(model.badge(for: "teri-1")?.devicePresence)
    }

    func testThePresenceIsKeptWhenAnotherSourcesBadgeIsThePrimaryOne() {
        var registry = FocusBadgeRegistry()
        registry.publish(tag: "cody-1", sourceKey: "a-pill", badge: FocusBadge(pill: "3", accessibilityLabel: "3 things"))
        registry.publish(tag: "cody-1", sourceKey: "z-devices",
                         badge: FocusBadge(detail: "iPhone can send here", accessibilityLabel: "iPhone can send here",
                                           devicePresence: "iPhone can send here"))
        let badge = registry.badge(for: "cody-1")
        XCTAssertEqual(badge?.pill, "3", "the pill source is still the primary one")
        XCTAssertEqual(badge?.devicePresence, "iPhone can send here")
    }

    func testThePresenceSurvivesNeedsYouCountsOnTheSameFocus() {
        var model = SidebarBadgeModel()
        model.setNeedsYou(NeedsYouCounts(blocking: ["cody-1": 2], waiting: [:]))
        model.setDevicePresence(["cody-1": "iPhone can send here"])
        let badge = model.badge(for: "cody-1")
        XCTAssertEqual(badge?.blocking, 2)
        XCTAssertEqual(badge?.devicePresence, "iPhone can send here")
    }

    func testThePresenceGoesWithTheDeviceAndLeavesNothingBehind() {
        var model = SidebarBadgeModel()
        model.setNeedsYou(NeedsYouCounts(blocking: ["cody-1": 1], waiting: [:]))
        model.setDevicePresence(["cody-1": "iPhone can send here"])
        model.setDevicePresence([:])
        XCTAssertNil(model.badge(for: "cody-1")?.devicePresence)
    }
}
