import XCTest

final class DeviceKindCopyTests: XCTestCase {
    func testKindsReadAsTheirProductNames() {
        XCTAssertEqual(DeviceKindCopy.label("iphone"), "iPhone")
        XCTAssertEqual(DeviceKindCopy.label("ipad"), "iPad")
        XCTAssertEqual(DeviceKindCopy.label("watch"), "Apple Watch")
    }

    func testAKindThisBuildDoesNotKnowReadsAsDevice() {
        XCTAssertEqual(DeviceKindCopy.label("vision"), "Device")
        XCTAssertEqual(DeviceKindCopy.label(""), "Device")
        XCTAssertEqual(DeviceKindCopy.label("unknown"), "Device")
    }

    func testAWatchAPhoneAndAnIPadCanHoldActAndAnythingElseCannot() {
        let watch = DeviceSummary(id: "dev_w", name: "Apple Watch", kind: "watch", pairedAt: Date(), tier: "watch")
        XCTAssertTrue(watch.canHoldAct)
        let phone = DeviceSummary(id: "dev_p", name: "iPhone", kind: "iphone", pairedAt: Date(), tier: "watch")
        XCTAssertTrue(phone.canHoldAct)
        let ipad = DeviceSummary(id: "dev_i", name: "iPad", kind: "ipad", pairedAt: Date(), tier: "watch")
        XCTAssertTrue(ipad.canHoldAct)
        let satellite = DeviceSummary(id: "dev_s", name: "sendai", kind: "satellite", pairedAt: Date())
        XCTAssertFalse(satellite.canHoldAct)
        let unknown = DeviceSummary(id: "dev_u", name: "X", kind: "unknown", pairedAt: Date())
        XCTAssertFalse(unknown.canHoldAct)
    }

    func testAnAppleTVReadsAsAppleTV() {
        XCTAssertEqual(DeviceKindCopy.label("appletv"), "Apple TV")
    }

    func testAnAppleTVCanNeverHoldActEvenWithAWatchTier() {
        let tv = DeviceSummary(id: "dev_t", name: "Living Room", kind: "appletv", pairedAt: Date(), tier: "watch")
        XCTAssertFalse(tv.canHoldAct)
        let tvNoTier = DeviceSummary(id: "dev_t2", name: "Den", kind: "appletv", pairedAt: Date())
        XCTAssertFalse(tvNoTier.canHoldAct)
    }
}
