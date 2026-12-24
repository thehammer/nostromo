// NostromoKit — TvDevicePortTests.swift
//
// How the Apple TV finds the primary's device listener and what it tells the person (D3, T2):
//   - the daemon advertises the HTTPS port in the Bonjour TXT key `device_port`; an older daemon (or an
//     unusable value) means the default, 47101;
//   - a discovered daemon carries its TXT record and exposes that port;
//   - the code is shown as "482 913", and the approve instruction and server key read as the TV copy says.

import XCTest
import Network
@testable import NostromoKit

final class TvDevicePortTests: XCTestCase {

    // MARK: - TXT `device_port`

    func testTheAdvertisedDevicePortIsUsed() {
        XCTAssertEqual(TvDevicePort.resolve(txt: ["device_port": "47200"]), 47200)
        XCTAssertEqual(TvDevicePort.resolve(txt: ["device_port": "1"]), 1)
        XCTAssertEqual(TvDevicePort.resolve(txt: ["device_port": "65535"]), 65535)
    }

    func testOtherTXTKeysDoNotChangeThePort() {
        XCTAssertEqual(TvDevicePort.resolve(txt: ["version": "9", "platform": "macos", "device_port": "47200"]), 47200)
        XCTAssertEqual(TvDevicePort.resolve(txt: ["port": "47200", "version": "9"]), 47101)
    }

    func testWithNoDevicePortTheDefaultIs47101() {
        XCTAssertEqual(TvDevicePort.resolve(txt: [:]), 47101)
        XCTAssertEqual(TvDevicePort.fallback, 47101)
    }

    func testAnUnusableDevicePortFallsBackTo47101() {
        for value in ["", "abc", "47x00", "0", "-1", "65536", "999999", "47200.5"] {
            XCTAssertEqual(TvDevicePort.resolve(txt: ["device_port": value]), 47101, "device_port=\(value)")
        }
    }

    // MARK: - DiscoveredDaemon

    private func service(_ name: String = "kobe") -> NWEndpoint {
        .service(name: name, type: "_nostromo._tcp", domain: "local.", interface: nil)
    }

    func testADiscoveredDaemonExposesTheDevicePortFromItsTXTRecord() throws {
        let daemon = try XCTUnwrap(DiscoveredDaemon.from(endpoint: service(), txt: ["device_port": "47200"]))
        XCTAssertEqual(daemon.devicePort, 47200)
        XCTAssertEqual(daemon.txt["device_port"], "47200")
    }

    func testADiscoveredDaemonWithNoTXTRecordUsesTheDefaultPort() throws {
        let daemon = try XCTUnwrap(DiscoveredDaemon.from(endpoint: service()))
        XCTAssertEqual(daemon.devicePort, 47101)
        XCTAssertTrue(daemon.txt.isEmpty)
    }

    func testADiscoveredDaemonWithAnUnusableDevicePortUsesTheDefaultPort() throws {
        let daemon = try XCTUnwrap(DiscoveredDaemon.from(endpoint: service(), txt: ["device_port": "0"]))
        XCTAssertEqual(daemon.devicePort, 47101)
    }

    func testTheTXTRecordDoesNotChangeWhichDaemonItIs() throws {
        let daemon = try XCTUnwrap(DiscoveredDaemon.from(endpoint: service("kobe"), txt: ["device_port": "47200"]))
        XCTAssertEqual(daemon.name, "kobe")
        XCTAssertEqual(daemon.hostName, "kobe.local")
        XCTAssertEqual(daemon.id, "kobe")
    }

    // MARK: - Copy

    func testTheCodeIsShownInTwoGroupsOfThree() {
        XCTAssertEqual(TvPairingCopy.splitCode("482913"), "482 913")
        XCTAssertEqual(TvPairingCopy.splitCode("123456"), "123 456")
    }

    func testACodeThatIsNotSixDigitsIsShownAsItIs() {
        XCTAssertEqual(TvPairingCopy.splitCode("1234"), "1234")
        XCTAssertEqual(TvPairingCopy.splitCode(""), "")
    }

    func testTheApproveInstructionNamesTheCommandWithTheUnsplitCodeAndTheServer() {
        XCTAssertEqual(TvPairingCopy.approveInstruction(code: "482913", server: "Kobe"),
                       "Approve this on your Nostromo server: `nostromo device approve 482913`, or in Kobe's Devices list")
    }

    func testTheServerKeyLineShowsTheFingerprint() {
        XCTAssertEqual(TvPairingCopy.serverKey("AE18 911D FE76 FBC9"), "Server key AE18 911D FE76 FBC9")
    }
}
