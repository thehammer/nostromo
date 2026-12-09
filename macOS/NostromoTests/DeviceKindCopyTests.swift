import XCTest
@testable import Nostromo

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

    func testAWatchHoldsNoActAndShowsNoActControl() {
        let watch = DeviceSummary(id: "dev_w", name: "Apple Watch", kind: "watch", pairedAt: Date(), tier: "watch")
        XCTAssertFalse(watch.canHoldAct)
        let phone = DeviceSummary(id: "dev_p", name: "iPhone", kind: "iphone", pairedAt: Date(), tier: "watch")
        XCTAssertTrue(phone.canHoldAct)
        let unknown = DeviceSummary(id: "dev_u", name: "X", kind: "unknown", pairedAt: Date())
        XCTAssertFalse(unknown.canHoldAct)
    }
}
