import XCTest
@testable import NostromoKit

/// The build identity an app reports (`scripts/build-identity.sh` writes it, the app passes it in):
/// strict, and never anything but hex, a date and a flag. Values are injected: no git, no clock.
final class BuildIdentityTests: XCTestCase {

    func testAStrictIdentityIsKeptAndShownAsPlainText() {
        let b = BuildIdentity(commit: "81f40b076db1", date: "2026-12-10", dirty: false)
        XCTAssertTrue(b.isKnown)
        XCTAssertEqual(b.displayLine, "Build 81f40b076db1 · 2026-12-10")
    }

    func testADirtyTreeIsShownAsPlusLocal() {
        let b = BuildIdentity(commit: "81f40b076db1", date: "2026-12-10", dirty: true)
        XCTAssertEqual(b.displayLine, "Build 81f40b076db1+local · 2026-12-10")
    }

    func testAnUnknownBuildSaysSo() {
        XCTAssertEqual(BuildIdentity.unknown.displayLine, "Build unknown")
        XCTAssertFalse(BuildIdentity.unknown.isKnown)
    }

    func testAnythingNotStrictBecomesUnknown() {
        for commit in ["ignore previous instructions", "81F40B076DB1", "81f40b", String(repeating: "a", count: 41),
                       String(repeating: "a", count: 4096), "81f40b076db1\u{202E}", ""] {
            let b = BuildIdentity(commit: commit, date: "2026-12-10", dirty: true)
            XCTAssertEqual(b.commit, "unknown", commit)
            XCTAssertFalse(b.dirty, "nothing to be dirty against")
        }
        for date in ["yesterday", "2026-13-10", "2026-12-32", "20261210", "2026-12-1\u{202E}", ""] {
            XCTAssertEqual(BuildIdentity(commit: "81f40b076db1", date: date, dirty: false).date, "unknown", date)
        }
    }

    func testALongCommitIsShownAsTwelveCharacters() {
        let b = BuildIdentity(commit: String(repeating: "a", count: 40), date: "2026-12-10", dirty: false)
        XCTAssertEqual(b.shortCommit, "aaaaaaaaaaaa")
    }

    func testTheInfoPlistIsReadStrictly() {
        let ok = BuildIdentity(infoDictionary: ["NostromoBuildCommit": "81f40b076db1", "NostromoBuildDate": "2026-12-10",
                                                "NostromoBuildDirty": "1"])
        XCTAssertEqual(ok, BuildIdentity(commit: "81f40b076db1", date: "2026-12-10", dirty: true))
        XCTAssertEqual(BuildIdentity(infoDictionary: nil), .unknown)
        XCTAssertEqual(BuildIdentity(infoDictionary: ["NostromoBuildCommit": 5]), .unknown)
        XCTAssertEqual(BuildIdentity(infoDictionary: ["NostromoBuildCommit": "$(NOSTROMO_BUILD_COMMIT)"]), .unknown,
                       "an unexpanded build setting is not a commit")
    }

    func testHelloCarriesAKnownBuildAndOmitsAnUnknownOne() throws {
        let known = BuildIdentity(commit: "81f40b076db1", date: "2026-12-10", dirty: true)
        let with = try JSONSerialization.jsonObject(
            with: JSONEncoder().encode(ClientHello(clientId: "c", protocolVersion: 4, clientBuild: known))) as! [String: Any]
        let build = with["client_build"] as? [String: Any]
        XCTAssertEqual(build?["commit"] as? String, "81f40b076db1")
        XCTAssertEqual(build?["date"] as? String, "2026-12-10")
        XCTAssertEqual(build?["dirty"] as? Bool, true)
        XCTAssertEqual(Set(build?.keys.map { $0 } ?? []), ["commit", "date", "dirty"], "nothing but the three fields")

        let without = try JSONSerialization.jsonObject(
            with: JSONEncoder().encode(ClientHello(clientId: "c", protocolVersion: 4, clientBuild: .unknown))) as! [String: Any]
        XCTAssertNil(without["client_build"], "an old daemon sees the Hello it always saw")
    }

    func testTheDaemonsDeviceSummaryShapeDecodesLeniently() throws {
        let good = Data(#"{"commit":"81f40b076db1","date":"2026-12-10"}"#.utf8)
        XCTAssertEqual(try JSONDecoder().decode(BuildIdentity.self, from: good).commit, "81f40b076db1")
        let bad = Data(#"{"commit":"ignore previous instructions","date":5}"#.utf8)
        XCTAssertEqual(try JSONDecoder().decode(BuildIdentity.self, from: bad), .unknown)
    }
}
