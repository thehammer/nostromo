// L5: needs UIKit's real window rendering (UIGraphicsImageRenderer, drawHierarchy) at the screen's scale: "This screen" must come back as an image of the window's own size, and must keep it in memory only, writing nothing to disk.

import XCTest
import UIKit
@testable import Nostromo

@MainActor
final class ScreenCaptureTests: XCTestCase {

    private func tempEntries() -> Set<String> {
        let names = (try? FileManager.default.contentsOfDirectory(atPath: NSTemporaryDirectory())) ?? []
        return Set(names)
    }

    func testACaptureIsAnImageOfTheWindowsSize() throws {
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 320, height: 480))
        let controller = UIViewController()
        controller.view.backgroundColor = .systemTeal
        window.rootViewController = controller
        window.makeKeyAndVisible()

        let image = try XCTUnwrap(ScreenCapture.capture(window: window))
        let scale = window.traitCollection.displayScale
        XCTAssertEqual(CGFloat(image.width), 320 * scale, accuracy: 1)
        XCTAssertEqual(CGFloat(image.height), 480 * scale, accuracy: 1)
    }

    func testAWindowWithNoSizeGivesNothing() {
        XCTAssertNil(ScreenCapture.capture(window: UIWindow(frame: .zero)))
    }

    func testACaptureWritesNothingToDisk() throws {
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 200, height: 200))
        window.rootViewController = UIViewController()
        window.makeKeyAndVisible()

        let before = tempEntries()
        _ = try XCTUnwrap(ScreenCapture.capture(window: window))
        XCTAssertEqual(tempEntries(), before)
    }
}
