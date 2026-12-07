import XCTest
import Combine

// `device_sharing_v1` on the Mac: the wire (golden frames in tests/fixtures/device_sharing, tolerant decoding,
// the three client verbs), `DeviceSharingStore` (state by tag, the verbs and their gestures, the notices) and
// the real `NostromodClient` (the verbs reach only a daemon that advertised `device_sharing_v1`).
//
// The attach-refused goldens in the same directory are not covered here: this change adds no Mac type for them.
//
// Mutations (to be run by hand), and the tests that fail for each:
//   W1 an unknown blocker/mark/send code fails the frame (strict enum decode)  -> testUnknownCodesAndWordsDecodeWithoutFailingTheFrame
//   W2 an unknown access word opens (anything but mac_only)                    -> testUnknownCodesAndWordsDecodeWithoutFailingTheFrame
//   W5 one malformed session entry blanks the list or fails the frame            -> testASessionEntryWithoutAReadableTagIsDroppedAndTheOthersStay, testAnEntryThatIsNotAnObjectIsDroppedAndTheOthersStay, testEverySessionEntryBeingUnreadableLeavesTheRestOfTheStateIntact
//   W6 a dropped entry is not counted (or a good one is)                          -> testASessionEntryWithoutAReadableTagIsDroppedAndTheOthersStay, testTheMixedStateGoldenDecodesEverySession
//   W3 gesture encoded as null/"" when nil                                      -> testTheSetEncodersWriteExactlyTheDocumentedKeys
//   W4 misspell a verb's type string                                            -> testTheSetEncodersWriteExactlyTheDocumentedKeys, testTheVerbsAreWrittenOnlyToADaemonThatAdvertisedDeviceSharing
//   S1 Keep sends a gesture                                                     -> testKeepSendsNoGesture
//   S2 Share sends no gesture / a fixed one                                     -> testShareSendsTheGivenGesture
//   S3 state kept without replacing by tag / entry shown without feature        -> testAStateReplacesTheLastOneAndEntriesAreByTag, testWithoutTheFeatureOrAConnectionThereIsNoEntry
//   S4 not_saved notice text, or an ok result that leaves it                    -> testANotSavedKeepSaysItIsKeptUntilRestart, testANotSavedShareSaysItWasNotShared, testAnOkResultClearsTheNotice
//   S5 connectionChanged sends a get to an unsupported daemon                   -> testAConnectionWithTheFeatureAsksForTheState, testAConnectionWithoutTheFeatureAsksForNothing
//   S6 lock glyph shown without the feature (isKeptOnThisMac ignores it)        -> testTheSidebarLockFollowsTheFeatureTheConnectionAndTheEntry
//   C1 drop the feature guard from one verb in NostromodClient                  -> testTheVerbsAreWrittenOnlyToADaemonThatAdvertisedDeviceSharing
final class DeviceSharingStoreTests: XCTestCase {

    // MARK: Fixtures

    private static let fixtures: URL = URL(fileURLWithPath: #filePath)   // .../macOS/NostromoTests/<this file>
        .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        .appendingPathComponent("tests/fixtures/device_sharing")

    private func fixtureData(_ name: String) throws -> Data {
        try Data(contentsOf: Self.fixtures.appendingPathComponent(name))
    }

    private func iso(_ text: String) -> Date { ISO8601DateFormatter().date(from: text)! }

    private func decodeFrame(_ json: String) throws -> DeviceSharingStateFrame {
        try JSONDecoder().decode(DeviceSharingStateFrame.self, from: Data(json.utf8))
    }

    private func encoded<T: Encodable>(_ value: T) throws -> [String: Any] {
        let data = try JSONEncoder().encode(value)
        return try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])
    }

    // MARK: Golden frames

    func testTheMixedStateGoldenDecodesEverySession() throws {
        let frame = try JSONDecoder().decode(DeviceSharingStateFrame.self, from: try fixtureData("state-mixed.json"))
        let state = frame.state
        XCTAssertEqual(state.setting, SharingSettingWire(share: true, remoteShell: false, unreasoned: false))
        XCTAssertEqual(state.available, .yes)
        XCTAssertEqual(state.health, .ok)
        XCTAssertTrue(state.uplinkConnected)
        XCTAssertEqual(state.sessions.map(\.tag), (1...8).map { "cody-\($0)" })

        func s(_ n: Int) -> SessionSharingWire { state.sessions[n - 1] }
        XCTAssertEqual(s(1).access, .send)
        XCTAssertEqual(s(1).action, .keep)
        XCTAssertEqual(s(1).shared, .none)

        XCTAssertEqual(s(2).access, .read)
        XCTAssertEqual(s(2).shared, .byYou)
        XCTAssertEqual(s(2).sharedAt, iso("2026-12-04T09:30:00Z"))
        XCTAssertEqual(s(2).marks, [SharingMarkWire(code: .workItem, at: iso("2026-12-03T15:00:00Z"))])
        XCTAssertEqual(s(2).sendBlockers, [.noDeviceAccepted])

        XCTAssertEqual(s(3).access, .macOnly)
        XCTAssertEqual(s(3).action, .share)
        XCTAssertEqual(s(3).blockers, [SharingBlockerWire(code: .remoteShell, at: iso("2026-12-04T08:05:00Z"), env: "production")])
        XCTAssertTrue(s(3).touchesRemoteShell)

        XCTAssertEqual(s(4).keptAt, iso("2026-12-04T10:00:00Z"))
        XCTAssertEqual(s(4).blockers.map(\.code), [.keptByYou])
        XCTAssertFalse(s(4).touchesRemoteShell)

        XCTAssertEqual(s(5).action, .none)
        XCTAssertEqual(s(5).blockers, [SharingBlockerWire(code: .protectedRepo, repo: "admin-portal")])

        XCTAssertEqual(s(6).blockers.first?.code, .propagated)
        XCTAssertEqual(s(6).blockers.first?.fromRemoteShell, true)
        XCTAssertEqual(s(6).marks.first?.fromRemoteShell, true)
        XCTAssertTrue(s(6).touchesRemoteShell)

        XCTAssertEqual(s(7).access, .read)
        XCTAssertEqual(s(7).shared, .byDefault)
        XCTAssertEqual(s(7).marks.map(\.code), [.seeded])
        XCTAssertEqual(s(7).sendBlockers, [.focusSwitchOff])

        XCTAssertEqual(s(8).blockers.map(\.code), [.noReasonRecorded])
        XCTAssertEqual(s(8).marks.map(\.code), [.noReasonRecorded])
        XCTAssertEqual(state.droppedSessions, 0, "every entry of the golden is readable")
    }

    func testTheNotOverridableResultGoldenDecodes() throws {
        let result = try JSONDecoder().decode(DeviceSharingResultWire.self, from: try fixtureData("result-not-overridable.json"))
        XCTAssertEqual(result, DeviceSharingResultWire(requestId: "r-session", ok: false, code: "not_overridable"))
    }

    func testAnOkResultHasNoCode() throws {
        let result = try JSONDecoder().decode(DeviceSharingResultWire.self,
                                              from: Data(#"{"type":"device_sharing_result","request_id":"r","ok":true}"#.utf8))
        XCTAssertEqual(result, DeviceSharingResultWire(requestId: "r", ok: true, code: nil))
    }

    // MARK: Tolerant decoding

    func testUnknownCodesAndWordsDecodeWithoutFailingTheFrame() throws {
        let json = """
        {"type":"device_sharing_state","state":{
          "setting":{"share_sessions_with_devices":true},
          "available":"quantum","health":"melted","uplink_connected":true,
          "sessions":[{"tag":"a","access":"wild","shared":"cosmic","action":"zap",
            "blockers":[{"code":"brand_new_blocker"},{"code":"kept_by_you"}],
            "marks":[{"code":"brand_new_mark"},{"code":"seeded"}],
            "send_blockers":["brand_new_send","focus_switch_off"]},
            {"tag":"b","access":"read","shared":"by_default","action":"keep"}]}}
        """
        let state = try decodeFrame(json).state
        XCTAssertEqual(state.available, .unknown)
        XCTAssertEqual(state.health, .unknown)
        XCTAssertEqual(state.sessions.count, 2, "one odd session does not take the others with it")
        let a = state.sessions[0]
        XCTAssertEqual(a.access, .macOnly, "an access word this app does not know reads as the most closed state")
        XCTAssertEqual(a.shared, .none)
        XCTAssertEqual(a.action, .none, "no button for an offer this app does not know")
        XCTAssertEqual(a.blockers.map(\.code), [.unknown, .keptByYou])
        XCTAssertEqual(a.marks.map(\.code), [.unknown, .seeded])
        XCTAssertEqual(a.sendBlockers, [.unknown, .focusSwitchOff])
        XCTAssertEqual(state.sessions[1].blockers, [], "missing lists decode as empty")
        XCTAssertEqual(state.sessions[1].access, .read)
    }

    // One entry the app cannot read is left out and counted; the other sessions, and everything else in the
    // frame, are still there.

    func testASessionEntryWithoutAReadableTagIsDroppedAndTheOthersStay() throws {
        let json = """
        {"type":"device_sharing_state","state":{
          "setting":{"share_sessions_with_devices":true,"also_share_remote_shell_sessions":true},
          "available":"yes","health":"not_saved","uplink_connected":true,
          "sessions":[{"tag":"a","access":"read","action":"keep"},
            {"access":"send","action":"keep"},
            {"tag":5,"access":"read"},
            {"tag":"c","access":"send","shared":"by_you"}]}}
        """
        let state = try decodeFrame(json).state

        XCTAssertEqual(state.sessions.map(\.tag), ["a", "c"], "the two unreadable entries are dropped, the rest kept in order")
        XCTAssertEqual(state.droppedSessions, 2)
        XCTAssertEqual(state.sessions[1].shared, .byYou, "a kept entry is intact")
        XCTAssertEqual(state.setting, SharingSettingWire(share: true, remoteShell: true, unreasoned: false))
        XCTAssertEqual(state.available, .yes)
        XCTAssertEqual(state.health, .notSaved)
        XCTAssertTrue(state.uplinkConnected)
    }

    func testAnEntryThatIsNotAnObjectIsDroppedAndTheOthersStay() throws {
        let json = #"{"state":{"setting":{"share_sessions_with_devices":true},"health":"ok","sessions":["oops",{"tag":"a","access":"read"},42,{"tag":"b","access":"mac_only"}]}}"#
        let state = try decodeFrame(json).state

        XCTAssertEqual(state.sessions.map(\.tag), ["a", "b"])
        XCTAssertEqual(state.droppedSessions, 2)
        XCTAssertTrue(state.setting.shareSessionsWithDevices)
        XCTAssertEqual(state.health, .ok)
    }

    func testEverySessionEntryBeingUnreadableLeavesTheRestOfTheStateIntact() throws {
        let json = #"{"state":{"setting":{"share_sessions_with_devices":true},"available":"yes","health":"ok","uplink_connected":true,"sessions":[{"access":"read"},"x"]}}"#
        let state = try decodeFrame(json).state

        XCTAssertEqual(state.sessions, [])
        XCTAssertEqual(state.droppedSessions, 2)
        XCTAssertTrue(state.setting.shareSessionsWithDevices, "the frame did not fail: the setting is still read")
        XCTAssertEqual(state.available, .yes)
        XCTAssertTrue(state.uplinkConnected)
    }

    func testAStoreKeepsTheReadableSessionsOfAFrameWithAnUnreadableOne() throws {
        let frame = try decodeFrame(#"{"state":{"setting":{},"sessions":[7,{"tag":"a","access":"read","action":"keep"}]}}"#)
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport)

        store.handle(.deviceSharingState(frame.state))

        XCTAssertEqual(store.entry(for: "a")?.access, .read, "the readable session still has its chip")
    }

    func testUnknownBlockerCodesStillCarryTheirOtherFields() throws {
        let json = #"{"state":{"setting":{},"sessions":[{"tag":"a","access":"mac_only","blockers":[{"code":"zzz","at":"2026-12-04T10:00:00Z","from_remote_shell":true}]}]}}"#
        let blocker = try XCTUnwrap(try decodeFrame(json).state.sessions.first?.blockers.first)
        XCTAssertEqual(blocker.code, .unknown)
        XCTAssertEqual(blocker.at, iso("2026-12-04T10:00:00Z"))
        XCTAssertTrue(blocker.fromRemoteShell, "an unknown code from a production shell still warns")
    }

    func testFractionalSecondTimestampsDecode() throws {
        let json = #"{"state":{"setting":{},"sessions":[{"tag":"a","access":"read","shared_at":"2026-12-04T09:30:00.250Z"}]}}"#
        XCTAssertNotNil(try decodeFrame(json).state.sessions.first?.sharedAt)
    }

    // MARK: Encoders

    func testTheSetEncodersWriteExactlyTheDocumentedKeys() throws {
        let withGesture = try encoded(ClientDeviceSharingSet(requestId: "r1", shareSessionsWithDevices: true,
                                                             alsoShareRemoteShellSessions: false, gesture: .click,
                                                             operatorNonce: "n1"))
        XCTAssertEqual(withGesture as NSDictionary, ["type": "device_sharing_set", "request_id": "r1",
                                                     "share_sessions_with_devices": true,
                                                     "also_share_remote_shell_sessions": false,
                                                     "gesture": "click", "operator_nonce": "n1"] as NSDictionary)

        let tightening = try encoded(ClientDeviceSharingSet(requestId: "r2", shareSessionsWithDevices: false,
                                                            alsoShareRemoteShellSessions: false, gesture: nil,
                                                            operatorNonce: "n1"))
        XCTAssertNil(tightening["gesture"], "no gesture key at all for a tightening")
        XCTAssertEqual(Set(tightening.keys), ["type", "request_id", "share_sessions_with_devices",
                                              "also_share_remote_shell_sessions", "operator_nonce"])

        let share = try encoded(ClientSessionSharingSet(requestId: "r3", tag: "cody-1", action: .share,
                                                        gesture: .voiceover, operatorNonce: "n1"))
        XCTAssertEqual(share as NSDictionary, ["type": "session_sharing_set", "request_id": "r3", "tag": "cody-1",
                                               "action": "share", "gesture": "voiceover",
                                               "operator_nonce": "n1"] as NSDictionary)

        let keep = try encoded(ClientSessionSharingSet(requestId: "r4", tag: "cody-1", action: .keep, gesture: nil,
                                                       operatorNonce: "n1"))
        XCTAssertEqual(keep as NSDictionary, ["type": "session_sharing_set", "request_id": "r4", "tag": "cody-1",
                                              "action": "keep", "operator_nonce": "n1"] as NSDictionary)

        let get = try encoded(ClientDeviceSharingGet(operatorNonce: "n1"))
        XCTAssertEqual(get as NSDictionary, ["type": "device_sharing_get", "operator_nonce": "n1"] as NSDictionary)
    }

    func testEveryGestureEncodesAsItsWord() throws {
        for (gesture, word) in [(SharingGesture.click, "click"), (.key, "key"), (.voiceover, "voiceover")] {
            let frame = try encoded(ClientDeviceSharingSet(requestId: "r", shareSessionsWithDevices: true,
                                                           alsoShareRemoteShellSessions: true, gesture: gesture,
                                                           operatorNonce: "n"))
            XCTAssertEqual(frame["gesture"] as? String, word)
        }
    }

    // MARK: Store: state and entries

    func testAStateReplacesTheLastOneAndEntriesAreByTag() {
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state([DSS.session("a", access: .read), DSS.session("b", access: .macOnly)]))
        XCTAssertEqual(store.entry(for: "a")?.access, .read)
        XCTAssertEqual(store.entry(for: "b")?.access, .macOnly)

        DSS.push(DSS.state([DSS.session("a", access: .send)]), to: store)

        XCTAssertEqual(store.entry(for: "a")?.access, .send, "the new state replaced the old entry for the tag")
        XCTAssertNil(store.entry(for: "b"), "a tag the daemon no longer lists has no entry")
    }

    func testAMissingEntryIsNil() {
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state([DSS.session("a")]))
        XCTAssertNil(store.entry(for: "built-in-fred"))
    }

    func testWithoutTheFeatureOrAConnectionThereIsNoEntry() {
        let transport = DSSTransport()
        let state = DSS.state([DSS.session("a", access: .read)])

        let neverConnected = DeviceSharingStore(transport: transport)
        neverConnected.handle(.deviceSharingState(state))
        XCTAssertNil(neverConnected.entry(for: "a"), "a state with no connection shows nothing")

        let oldDaemon = DeviceSharingStore(transport: transport)
        oldDaemon.connectionChanged(connected: true, supported: false)
        oldDaemon.handle(.deviceSharingState(state))
        XCTAssertNil(oldDaemon.entry(for: "a"), "a daemon without the feature shows nothing")

        let store = DSS.connectedStore(transport, state: state)
        XCTAssertNotNil(store.entry(for: "a"), "precondition")
        store.connectionChanged(connected: false, supported: false)
        XCTAssertNil(store.entry(for: "a"), "a lost connection takes the chips away")
        XCTAssertNil(store.state)
    }

    func testTheSidebarLockFollowsTheFeatureTheConnectionAndTheEntry() {
        let transport = DSSTransport()
        let state = DSS.state([DSS.session("kept", access: .macOnly), DSS.session("open", access: .read)])

        let withoutFeature = DeviceSharingStore(transport: transport)
        withoutFeature.connectionChanged(connected: true, supported: false)
        withoutFeature.handle(.deviceSharingState(state))
        XCTAssertFalse(withoutFeature.isKeptOnThisMac("kept"), "no lock without the feature")

        let store = DSS.connectedStore(transport, state: state)
        XCTAssertTrue(store.isKeptOnThisMac("kept"))
        XCTAssertFalse(store.isKeptOnThisMac("open"))
        XCTAssertFalse(store.isKeptOnThisMac("not-listed"), "a session with no entry has no lock")
    }

    // MARK: Store: connection

    func testAConnectionWithTheFeatureAsksForTheState() {
        let transport = DSSTransport()
        let store = DeviceSharingStore(transport: transport)
        store.connectionChanged(connected: true, supported: true)
        XCTAssertEqual(transport.gets, 1)
        XCTAssertTrue(transport.sentNothingButGets)
        XCTAssertTrue(store.featurePresent)
        XCTAssertTrue(store.connected)
    }

    func testAConnectionWithoutTheFeatureAsksForNothing() {
        let transport = DSSTransport()
        let store = DeviceSharingStore(transport: transport)
        store.connectionChanged(connected: true, supported: false)
        XCTAssertEqual(transport.gets, 0)
        store.connectionChanged(connected: false, supported: false)
        XCTAssertEqual(transport.gets, 0)
        XCTAssertFalse(store.featurePresent)
    }

    // MARK: Store: verbs

    func testKeepSendsNoGesture() {
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state([DSS.session("a", access: .read, action: .keep)]))
        store.keep(tag: "a")
        XCTAssertEqual(transport.sessions, [.init(tag: "a", action: .keep, gesture: nil)])
        XCTAssertTrue(transport.settings.isEmpty)
    }

    func testShareSendsTheGivenGesture() {
        for gesture in [SharingGesture.click, .key, .voiceover] {
            let transport = DSSTransport()
            let store = DSS.connectedStore(transport, state: DSS.state([DSS.session("a", action: .share)]))
            store.share(tag: "a", gesture: gesture)
            XCTAssertEqual(transport.sessions, [.init(tag: "a", action: .share, gesture: gesture)], "\(gesture)")
        }
    }

    func testTheSettingIsSentWithTheGestureGiven() {
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state())
        store.setSetting(share: true, alsoShareRemoteShell: false, gesture: .key)
        store.setSetting(share: false, alsoShareRemoteShell: false, gesture: nil)
        XCTAssertEqual(transport.settings, [.init(share: true, alsoShareRemoteShell: false, gesture: .key),
                                            .init(share: false, alsoShareRemoteShell: false, gesture: nil)])
    }

    func testEachRequestHasItsOwnId() {
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state())
        store.keep(tag: "a")
        let first = transport.lastRequestId
        store.keep(tag: "a")
        XCTAssertNotNil(first)
        XCTAssertNotEqual(first, transport.lastRequestId)
    }

    // MARK: Store: results

    func testANotSavedKeepSaysItIsKeptUntilRestart() {
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state([DSS.session("a", action: .keep)]))
        store.keep(tag: "a")
        store.handle(DSS.result(transport.lastRequestId!, ok: false, code: "not_saved"))
        XCTAssertEqual(store.sessionNotices["a"], "Kept on this Mac until Nostromo restarts: couldn't save.")
    }

    func testANotSavedShareSaysItWasNotShared() {
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state([DSS.session("a", action: .share)]))
        store.share(tag: "a", gesture: .click)
        store.handle(DSS.result(transport.lastRequestId!, ok: false, code: "not_saved"))
        XCTAssertEqual(store.sessionNotices["a"], "Couldn't save, so this session was not shared.")
    }

    func testANotSavedSettingSaysItDidNotChange() {
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state())
        store.setSetting(share: true, alsoShareRemoteShell: false, gesture: .click)
        store.handle(DSS.result(transport.lastRequestId!, ok: false, code: "not_saved"))
        XCTAssertEqual(store.settingNotice, "Couldn't save, so the setting did not change.")
        XCTAssertTrue(store.sessionNotices.isEmpty, "a setting's refusal is not a session's")
    }

    func testAnOkResultClearsTheNotice() {
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state([DSS.session("a", action: .keep)]))
        store.keep(tag: "a")
        let failing = transport.lastRequestId!
        store.keep(tag: "a")
        let succeeding = transport.lastRequestId!
        store.handle(DSS.result(failing, ok: false, code: "not_saved"))
        XCTAssertNotNil(store.sessionNotices["a"], "precondition")

        store.handle(DSS.result(succeeding, ok: true))

        XCTAssertNil(store.sessionNotices["a"])
    }

    func testANewRequestClearsTheLastNoticeAtOnce() {
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state([DSS.session("a", action: .share)]))
        store.share(tag: "a", gesture: .click)
        store.handle(DSS.result(transport.lastRequestId!, ok: false, code: "not_overridable"))
        XCTAssertEqual(store.sessionNotices["a"], "This session can't be shared from here.")

        store.share(tag: "a", gesture: .click)

        XCTAssertNil(store.sessionNotices["a"])
    }

    func testAResultForNoRequestOfOursChangesNothing() {
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state([DSS.session("a", action: .share)]))
        store.handle(DSS.result("someone-elses", ok: false, code: "not_saved"))
        XCTAssertTrue(store.sessionNotices.isEmpty)
        XCTAssertNil(store.settingNotice)
    }

    func testSharingUnavailableReadsTheHealthTheDaemonLastReported() {
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state([DSS.session("a", action: .share)],
                                                                    health: .sensitiveListUnreadable))
        store.share(tag: "a", gesture: .click)
        store.handle(DSS.result(transport.lastRequestId!, ok: false, code: "sharing_unavailable"))
        XCTAssertEqual(store.sessionNotices["a"],
                       "Nostromo can't read its list of sensitive sessions, so everything is kept on this Mac.")
    }

    func testAnUnknownResultCodeIsNamed() {
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state([DSS.session("a", action: .share)]))
        store.share(tag: "a", gesture: .click)
        store.handle(DSS.result(transport.lastRequestId!, ok: false, code: "disk_on_fire"))
        XCTAssertEqual(store.sessionNotices["a"], "Couldn't change this: disk_on_fire.")
    }

    func testALostConnectionForgetsNoticesAndPendingRequests() {
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state([DSS.session("a", action: .share)]))
        store.share(tag: "a", gesture: .click)
        let id = transport.lastRequestId!
        store.connectionChanged(connected: false, supported: false)
        store.connectionChanged(connected: true, supported: true)
        store.handle(DSS.result(id, ok: false, code: "not_saved"))
        XCTAssertTrue(store.sessionNotices.isEmpty, "an answer from a connection that is gone is not shown")
    }

    func testTheStorePublishesWhenItsStateChanges() {
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state([DSS.session("a", access: .read)]))
        var changes = 0
        let sub = store.objectWillChange.sink { changes += 1 }
        defer { sub.cancel() }

        DSS.push(DSS.state([DSS.session("a", access: .send)]), to: store)

        XCTAssertGreaterThan(changes, 0)
    }

    // MARK: NostromodClient

    private var daemon: FakeDaemon!
    private var client: NostromodClient?

    override func tearDown() {
        client = nil      // the client reconnects only while it is alive
        daemon?.stop()
        daemon = nil
        super.tearDown()
    }

    private func pumpUntil(_ seconds: TimeInterval, _ condition: () -> Bool) -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline {
            if condition() { return true }
            RunLoop.main.run(mode: .default, before: Date(timeIntervalSinceNow: 0.02))
        }
        return condition()
    }

    private func connect(features: [String]?, file: StaticString = #filePath, line: UInt = #line) throws -> NostromodClient {
        client = nil
        daemon?.stop()
        daemon = FakeDaemon(scripts: [.init(features: features, operatorNonce: "nonce-sharing")])
        try daemon.start()
        let c = NostromodClient(socketPath: daemon.path)
        client = c
        c.start()
        XCTAssertTrue(pumpUntil(5) { c.connected.value },
                      "the client never finished its handshake with a daemon advertising \(String(describing: features))",
                      file: file, line: line)
        return c
    }

    private func framesAfterPingSentinel(_ c: NostromodClient, file: StaticString = #filePath, line: UInt = #line) -> [FakeDaemon.Frame] {
        let before = daemon.frames(connection: 0, ofType: "ping").count
        c.ping()
        XCTAssertTrue(pumpUntil(5) { self.daemon.frames(connection: 0, ofType: "ping").count > before },
                      "the ping sentinel never reached the daemon", file: file, line: line)
        return daemon.frames(connection: 0)
    }

    private let verbs: Set<String> = ["device_sharing_get", "device_sharing_set", "session_sharing_set"]

    private func callAllThree(_ c: NostromodClient) -> [Bool] {
        [c.deviceSharingGet(),
         c.deviceSharingSet(requestId: "r1", share: true, alsoShareRemoteShell: false, gesture: .click),
         c.sessionSharingSet(requestId: "r2", tag: "cody-1", action: .share, gesture: .click)]
    }

    func testTheVerbsAreWrittenToADaemonThatAdvertisedDeviceSharing() throws {
        let c = try connect(features: ["device_sharing_v1"])
        XCTAssertTrue(c.daemonAdvertisesDeviceSharing)
        XCTAssertEqual(callAllThree(c), [true, true, true])
        let frames = framesAfterPingSentinel(c).filter { verbs.contains($0.type) }
        XCTAssertEqual(frames.map(\.type), ["device_sharing_get", "device_sharing_set", "session_sharing_set"])
        XCTAssertEqual(frames[0].json as NSDictionary,
                       ["type": "device_sharing_get", "operator_nonce": "nonce-sharing"] as NSDictionary)
        XCTAssertEqual(frames[1].json as NSDictionary,
                       ["type": "device_sharing_set", "request_id": "r1", "share_sessions_with_devices": true,
                        "also_share_remote_shell_sessions": false, "gesture": "click",
                        "operator_nonce": "nonce-sharing"] as NSDictionary)
        XCTAssertEqual(frames[2].json as NSDictionary,
                       ["type": "session_sharing_set", "request_id": "r2", "tag": "cody-1", "action": "share",
                        "gesture": "click", "operator_nonce": "nonce-sharing"] as NSDictionary)
    }

    func testTheVerbsAreWrittenOnlyToADaemonThatAdvertisedDeviceSharing() throws {
        // `devices` (a different feature) is not enough.
        for features: [String]? in [nil, [], ["devices"], ["work", "presence"]] {
            let c = try connect(features: features)
            XCTAssertFalse(c.daemonAdvertisesDeviceSharing, "\(String(describing: features))")
            XCTAssertEqual(callAllThree(c), [false, false, false], "each verb says nothing was written: \(String(describing: features))")
            let frames = framesAfterPingSentinel(c).filter { verbs.contains($0.type) }
            XCTAssertEqual(frames.count, 0, "nothing reaches a daemon advertising \(String(describing: features)): \(frames.map(\.type))")
        }
    }

    func testTheKeepFrameCarriesNoGestureKey() throws {
        let c = try connect(features: ["device_sharing_v1"])
        XCTAssertTrue(c.sessionSharingSet(requestId: "r9", tag: "cody-2", action: .keep, gesture: nil))
        let frame = try XCTUnwrap(framesAfterPingSentinel(c).first { $0.type == "session_sharing_set" })
        XCTAssertNil(frame.json["gesture"], "a tightening has no gesture key: \(frame.json)")
        XCTAssertEqual(frame.json["action"] as? String, "keep")
    }
}
