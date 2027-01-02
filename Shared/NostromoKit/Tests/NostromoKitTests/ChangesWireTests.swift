// NostromoKit — ChangesWireTests.swift
//
// What a phone reads from a `changes_device_state` frame (wire spelling: `src/ipc/changes_device.rs`),
// and the one thing it says back, `changes_watch`.

import XCTest
@testable import NostromoKit

private typealias F = ChangesFixtures

final class ChangesWireTests: XCTestCase {

    private func decode(_ json: String, file: StaticString = #filePath,
                        line: UInt = #line) throws -> (host: String?, state: ChangesDeviceState) {
        let hosted = ServerMsg.decodeHosted(from: Data(json.utf8))
        guard case .changesDeviceState(let state) = hosted.msg else {
            XCTFail("not read as changes_device_state", file: file, line: line)
            throw CocoaError(.coderReadCorrupt)
        }
        return (hosted.host, state)
    }

    private func row(_ number: Int, owner: String = #"{"kind":"unknown"}"#) -> String {
        #"{"repo":"example-org/app","number":\#(number),"url":"https://github.com/example-org/app/pull/\#(number)","title":"Change \#(number)","group":"waiting","lifecycle":"open","owner":\#(owner)}"#
    }

    func testAnOpenFrameCarriesEverythingTheMacSaid() throws {
        let (host, state) = try decode(#"{"type":"changes_device_state","host":"attic","gate":"open","rows":[\#(row(1)),\#(row(2))],"withheld_count":3,"truncated":true,"checked_at":"2026-11-14T21:12:00Z","poll":{"state":"rate_limited","until":"2026-11-14T21:40:00Z"},"token":"ok","updated_at":"2026-11-14T21:12:01Z"}"#)

        XCTAssertEqual(host, "attic")
        XCTAssertEqual(state.gate, .open)
        XCTAssertEqual(state.rows.map(\.pr.number), [1, 2])
        XCTAssertEqual(state.withheldCount, 3)
        XCTAssertTrue(state.truncated)
        XCTAssertEqual(state.checkedAt, F.at("2026-11-14T21:12:00Z"))
        XCTAssertEqual(state.poll, ChangesPoll(state: .rateLimited, until: F.at("2026-11-14T21:40:00Z")))
        XCTAssertEqual(state.token, .ok)
        XCTAssertEqual(state.updatedAt, F.at("2026-11-14T21:12:01Z"))
    }

    func testTheFrameOfThePairedMacNamesNoHost() throws {
        XCTAssertNil(try decode(#"{"type":"changes_device_state","gate":"open"}"#).host)
    }

    func testAWorkMacsFrameHoldsAGateAndNothingElse() throws {
        let (_, state) = try decode(#"{"type":"changes_device_state","host":"office","gate":"stays_on_host"}"#)

        XCTAssertEqual(state, ChangesDeviceState(gate: .staysOnHost))
    }

    func testGateWordsAndAnythingElseIsUnknown() throws {
        let words: [(String, ChangesGate)] = [
            (#","gate":"open""#, .open), (#","gate":"stays_on_host""#, .staysOnHost), (#","gate":"off""#, .off),
            (#","gate":"sideways""#, .unknown), ("", .unknown),
        ]
        for (json, expected) in words {
            XCTAssertEqual(try decode(#"{"type":"changes_device_state"\#(json)}"#).state.gate, expected, json)
        }
    }

    func testPollWords() throws {
        let words: [(String, ChangesPollState)] = [
            ("ok", .ok), ("rate_limited", .rateLimited), ("failing", .failing),
            ("never_checked", .neverChecked), ("napping", .unknown),
        ]
        for (word, expected) in words {
            let state = try decode(#"{"type":"changes_device_state","gate":"open","poll":{"state":"\#(word)"}}"#).state
            XCTAssertEqual(state.poll, ChangesPoll(state: expected), word)
        }
    }

    func testTokenWords() throws {
        func token(_ json: String) throws -> ChangesTokenState? {
            try decode(#"{"type":"changes_device_state","gate":"open"\#(json)}"#).state.token
        }
        XCTAssertEqual(try token(#","token":"ok""#), .ok)
        XCTAssertEqual(try token(#","token":"missing""#), .missing)
        XCTAssertEqual(try token(#","token":"sideways""#), .unknown)
        XCTAssertNil(try token(""))
    }

    func testARowThatCannotBeReadIsDroppedAndTheOthersStay() throws {
        let broken = #"{"repo":"example-org/app","title":"no number"}"#
        let (_, state) = try decode(#"{"type":"changes_device_state","gate":"open","rows":[\#(row(1)),\#(broken),7,\#(row(3))]}"#)

        XCTAssertEqual(state.rows.map(\.pr.number), [1, 3])
    }

    func testAnOwnedRowSaysASessionOwnsItWithoutSayingWhich() throws {
        let (_, state) = try decode(#"{"type":"changes_device_state","gate":"open","rows":[\#(row(1, owner: #"{"kind":"owned"}"#)),\#(row(2))]}"#)

        XCTAssertEqual(state.rows.map(\.ownedHidden), [true, false])
        XCTAssertEqual(state.rows.map(\.pr.owner.kind), [.unknown, .unknown])
        XCTAssertNil(state.rows.first?.pr.owner.tag)
    }

    // MARK: - changes_watch

    func testChangesWatchSaysWhetherTheTabIsLookedAtAndWhetherToCheckNow() throws {
        for (visible, refresh) in [(true, false), (true, true), (false, false)] {
            let data = try JSONEncoder().encode(ClientChangesWatch(visible: visible, refresh: refresh))
            let object = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])

            XCTAssertEqual(Set(object.keys), ["type", "visible", "refresh"])
            XCTAssertEqual(object["type"] as? String, "changes_watch")
            XCTAssertEqual(object["visible"] as? Bool, visible)
            XCTAssertEqual(object["refresh"] as? Bool, refresh)
        }
    }

    func testAPairedPhoneMaySendChangesWatchButNoOtherNetworkPeerMay() {
        XCTAssertTrue(OutboundPolicy.pairedDeviceTypes.contains("changes_watch"))
        XCTAssertFalse(OutboundPolicy.allowedTypes.contains("changes_watch"))
        XCTAssertTrue(OutboundPolicy.allows(type: "changes_watch"))
    }
}
