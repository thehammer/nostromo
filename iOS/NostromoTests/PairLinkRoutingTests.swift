// L5: needs the iOS app process: the `nostromo` URL scheme must be registered in the built app's
// Info.plist (what lets the system Camera hand a QR to Nostromo), and the app's URL handler must
// route a valid pairing link to the confirmation step and refuse a malformed one without sending
// anything.

import XCTest
import NostromoKit
@testable import Nostromo

@MainActor
final class PairLinkRoutingTests: XCTestCase {

    func testTheBuiltAppRegistersTheNostromoURLScheme() throws {
        let types = try XCTUnwrap(Bundle.main.object(forInfoDictionaryKey: "CFBundleURLTypes") as? [[String: Any]])
        let schemes = types.flatMap { $0["CFBundleURLSchemes"] as? [String] ?? [] }
        XCTAssertTrue(schemes.contains("nostromo"))
    }

    func testTheBuiltAppDeclaresTheCameraAndLocalNetworkReasons() {
        XCTAssertEqual(Bundle.main.object(forInfoDictionaryKey: "NSCameraUsageDescription") as? String,
                       "Nostromo uses the camera only to scan the pairing code shown on your Mac.")
        XCTAssertNotNil(Bundle.main.object(forInfoDictionaryKey: "NSLocalNetworkUsageDescription"))
    }

    func testAValidLinkIsHandedToTheConfirmationStep() throws {
        let session = AppSession(credentials: InMemoryDeviceCredentialStore())
        session.handle(url: try XCTUnwrap(URL(string: "nostromo://pair?v=1&host=10.0.0.5&port=47101&code=123456")))
        XCTAssertEqual(session.pendingLink, PairLink(host: "10.0.0.5", port: 47101, code: "123456"))
        XCTAssertNil(session.linkError)
    }

    func testAMalformedLinkShowsAnErrorAndSendsNothing() throws {
        let session = AppSession(credentials: InMemoryDeviceCredentialStore())
        session.handle(url: try XCTUnwrap(URL(string: "nostromo://pair?v=1&host=10.0.0.5&port=47101&code=12")))
        XCTAssertNil(session.pendingLink)
        XCTAssertNotNil(session.linkError)
        XCTAssertNil(session.store, "no client was created for a bad link")
    }

    // MARK: - nostromo://approval (any app can open it: it only navigates, only to what can be opened by hand)

    func testAnApprovalLinkOnAnUnpairedPhoneOpensNothingAndSaysToPairFirst() throws {
        let session = AppSession(credentials: InMemoryDeviceCredentialStore())
        session.handle(url: try XCTUnwrap(URL(string: "nostromo://approval?host=sendai&tag=claudia-7f3a9c")))
        XCTAssertNil(session.approvalChat)
        XCTAssertFalse(session.approvalQueueRequested)
        XCTAssertEqual(session.linkError, "Pair this phone first.")
        XCTAssertNil(session.pendingLink)
    }

    func testAnApprovalLinkWithAnUnknownHostAndAPrimaryTagOpensNothing() throws {
        let session = AppSession(credentials: InMemoryDeviceCredentialStore())
        session.handle(url: try XCTUnwrap(URL(string: "nostromo://approval?host=zzz&tag=perri")))
        XCTAssertNil(session.approvalChat)
        XCTAssertFalse(session.approvalQueueRequested)
    }

    func testAMalformedApprovalLinkDoesNothingAtAll() throws {
        let session = AppSession(credentials: InMemoryDeviceCredentialStore())
        session.handle(url: try XCTUnwrap(URL(string: "nostromo://approval?host=ZZZ&tag=perri")))
        XCTAssertNil(session.approvalChat)
        XCTAssertNil(session.linkError)
    }
}
