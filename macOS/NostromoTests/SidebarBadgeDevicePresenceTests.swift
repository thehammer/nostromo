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
