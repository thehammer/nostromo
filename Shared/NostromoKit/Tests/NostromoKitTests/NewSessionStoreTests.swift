// NostromoKit — NewSessionStoreTests.swift
//
// Starting a session on a personal Mac from this device, with the real stack and the fakes at the edges
// (software key, fake authenticator, fake transport, hand-moved clocks). What these guard:
//   * the form only ever fills with the chosen Mac's answer to the latest read;
//   * a device that may not act, or a Mac that has not accepted it, sends no create;
//   * one tap is one signed `device_act_session_create`; a lost answer or a reconnect signs nothing more;
//   * success says the new session once the Mac's focus list has it, so its chat is never opened early;
//     after 15 s without it the form says where to look; every refusal keeps the form and says why.
//
// Nothing here uses the wall clock: the rig's clocks move by hand.

import XCTest
import LocalAuthentication
@testable import NostromoKit

/// The Macs the phone knows of, as `hostEntries` reads them.
private final class Macs {
    var entries: [HostEntry] = []

    init(_ satellites: [String]) {
        entries = [HostEntry(name: "studio", egress: .personal, isPrimary: true, connected: true)]
            + satellites.map { HostEntry(name: $0, egress: .personal, isPrimary: false, connected: true) }
    }

    func setConnected(_ name: String, _ up: Bool) {
        entries = entries.map {
            $0.name == name ? HostEntry(name: name, egress: $0.egress, isPrimary: false, connected: up) : $0
        }
    }
}

/// The focus lists the phone holds, as `hasFocus` reads them. By default every started session is already
/// listed; a test of the wait turns that off and lists focuses by hand.
private final class Focuses {
    var listsEverything = true
    private var listed: Set<String> = []

    func add(_ host: String, _ tag: String) { listed.insert("\(host)|\(tag)") }
    func has(_ host: String, _ tag: String) -> Bool { listsEverything || listed.contains("\(host)|\(tag)") }
}

@MainActor
final class NewSessionStoreTests: XCTestCase {

    private static let noAnswerLine = "No answer. Check Sessions before trying again."

    private struct Setup {
        let rig: ActRig
        let store: NewSessionStore
        let macs: Macs
        let focuses: Focuses
        let defaults: UserDefaults
    }

    // MARK: - Helpers

    private func makeDefaults() throws -> UserDefaults {
        let suite = "NewSessionStoreTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        return defaults
    }

    private func makeSetup(satellites: [String] = ["mac-b"], accepted: [String]? = nil, tier: ActTier = .act,
                           features: Set<String> = ["act"], connected: Bool = true,
                           defaults: UserDefaults? = nil, cards: Bool = true) async throws -> Setup {
        let rig = ActRig(connected: connected, features: features)
        rig.transport.primaryHostName = "studio"
        rig.feedState(tier: tier, keyId: rig.keyId, hostsAccepted: accepted ?? satellites)
        let macs = Macs(satellites)
        let focuses = Focuses()
        let kept = try defaults ?? makeDefaults()
        let store = NewSessionStore(transport: rig.transport, client: rig.client, store: rig.store,
                                    session: rig.session, clock: rig.clock, defaults: kept,
                                    hostEntries: { macs.entries },
                                    hasFocus: { focuses.has($0, $1) })
        await actPump()
        let setup = Setup(rig: rig, store: store, macs: macs, focuses: focuses, defaults: kept)
        if cards {
            for name in satellites { await deliver(setup, card(name)) }
        }
        return setup
    }

    private func card(_ host: String, _ gate: NewSessionGate = .open) -> HostedServerMsg {
        HostedServerMsg(host: host, msg: .deviceSessionsCard(
            DeviceSessionsCardWire(host: host, supported: true, gate: gate)))
    }

    private func deliver(_ setup: Setup, _ frame: HostedServerMsg) async {
        setup.rig.transport.frames.send(frame)
        await actPump()
    }

    private func reads(_ setup: Setup) -> [[String: Any]] { setup.rig.transport.sends("new_session_options_get") }
    private func creates(_ setup: Setup) -> [[String: Any]] { setup.rig.transport.sends("device_act_session_create") }
    private func createData(_ setup: Setup) -> [Data] { setup.rig.transport.sendData("device_act_session_create") }
    private func statusReads(_ setup: Setup) -> [[String: Any]] { setup.rig.transport.sends("device_act_status") }

    private func requestId(_ setup: Setup) throws -> String {
        try XCTUnwrap(reads(setup).last?["request_id"] as? String, "a read of the choices was sent")
    }

    private func actionId(_ frame: [String: Any]) throws -> String {
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        return try XCTUnwrap(proof["action_id"] as? String)
    }

    private func createdAtMs(_ frame: [String: Any]) throws -> UInt64 {
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        return try XCTUnwrap((proof["created_at_ms"] as? NSNumber)?.uint64Value)
    }

    private func choices(_ requestId: String, host: String = "mac-b", gate: NewSessionGate = .open,
                         agents: [NewSessionAgentWire]? = nil,
                         projects: [String] = ["blog", "notes-app"]) -> HostedServerMsg {
        let open = gate == .open
        let offered = agents ?? [NewSessionAgentWire(name: "claudia"),
                                 NewSessionAgentWire(name: "cody", model: "sonnet", effort: "high")]
        let models = [ModelFamilyWire(alias: "sonnet", displayName: "Sonnet", resolved: nil,
                                      efforts: ["low", "high"], rank: 1)]
        return HostedServerMsg(host: host, msg: .newSessionOptions(NewSessionOptionsWire(
            host: host, requestId: requestId, gate: gate, agents: open ? offered : [],
            defaultAgent: open ? "cody" : nil, models: open ? models : [], projects: open ? projects : [])))
    }

    /// Opens the sheet and answers the read for `host`.
    private func openAndLoad(_ setup: Setup, host: String = "mac-b",
                             agents: [NewSessionAgentWire]? = nil) async throws {
        setup.store.open()
        await actEventually("the choices are asked for") { !self.reads(setup).isEmpty }
        await deliver(setup, choices(try requestId(setup), host: host, agents: agents))
        XCTAssertEqual(setup.store.options, .loaded)
    }

    private func ready(satellites: [String] = ["mac-b"], defaults: UserDefaults? = nil) async throws -> Setup {
        let setup = try await makeSetup(satellites: satellites, defaults: defaults)
        try await openAndLoad(setup, host: satellites.sorted()[0])
        return setup
    }

    /// Taps Create and waits until it is on the wire; returns its action id.
    @discardableResult
    private func tapAndSend(_ setup: Setup) async throws -> String {
        let before = creates(setup).count
        setup.store.createTapped()
        await actEventually("the create is sent") { self.creates(setup).count == before + 1 }
        return try actionId(try XCTUnwrap(creates(setup).last))
    }

    /// A create that was sent and has had no answer for more than 30 s.
    @discardableResult
    private func makeNoAnswer(_ setup: Setup) async throws -> String {
        let id = try await tapAndSend(setup)
        setup.rig.time.advance(seconds: 31)
        setup.store.checkTimeouts()
        XCTAssertEqual(setup.store.create, .noAnswer)
        return id
    }

    private func result(_ setup: Setup, _ id: String, _ state: ActResultState, host: String = "mac-b",
                        reason: ActRefusalReason? = nil) async {
        await deliver(setup, actResultFrame(id, state, host: host, reason: reason))
    }

    private func started(_ setup: Setup, _ id: String, tag: String = "cody-1a2b3c4d") async {
        await deliver(setup, HostedServerMsg(host: "mac-b", msg: .deviceActResult(
            DeviceActResultWire(actionId: id, host: "mac-b", state: .sessionStarted, tag: tag))))
    }

    private func startedValue(_ setup: Setup, file: StaticString = #filePath,
                              line: UInt = #line) -> NewSessionStore.Started? {
        guard case .started(let value) = setup.store.create else {
            XCTFail("expected started, was \(setup.store.create)", file: file, line: line)
            return nil
        }
        return value
    }

    private func holdAtFaceID(_ setup: Setup) async {
        setup.rig.authenticator.mode = .suspend
        setup.store.createTapped()
        await actEventually("Face ID is up") { setup.rig.authenticator.pendingCount == 1 }
    }

    private func passFaceID(_ setup: Setup) {
        setup.rig.authenticator.resumePending(with: SpyContext())
        setup.rig.authenticator.mode = .succeed
    }

    // MARK: - Opening and reading the choices

    func testTheWindows() {
        XCTAssertEqual(NewSessionStore.optionsWindow, .seconds(20))
        XCTAssertEqual(NewSessionStore.answerWindow, .seconds(30))
        XCTAssertEqual(NewSessionStore.statusAfter, .seconds(8))
        XCTAssertEqual(NewSessionStore.focusWindow, .seconds(15))
    }

    func testOpeningAsksTheOnlyEligibleMacForItsChoicesAndNeedsNoFaceID() async throws {
        let setup = try await makeSetup()
        XCTAssertTrue(reads(setup).isEmpty, "nothing is asked before the sheet opens")

        setup.store.open()
        await actSettle()

        XCTAssertEqual(setup.store.host, "mac-b")
        XCTAssertEqual(setup.store.hosts.map(\.name), ["mac-b"])
        XCTAssertFalse(NewSessionHosts.showsHostRow(setup.store.hosts))
        XCTAssertEqual(setup.store.options, .loading)
        XCTAssertEqual(reads(setup).count, 1)
        XCTAssertEqual(Set(reads(setup)[0].keys), ["type", "host", "request_id"])
        XCTAssertEqual(reads(setup)[0]["host"] as? String, "mac-b")
        XCTAssertFalse((try requestId(setup)).isEmpty)
        XCTAssertFalse(setup.store.canCreate)
        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
    }

    func testTheChosenMacsAnswerFillsTheForm() async throws {
        let setup = try await ready()

        XCTAssertEqual(setup.store.form.agents.map(\.name), ["claudia", "cody"])
        XCTAssertEqual(setup.store.form.projects, ["blog", "notes-app"])
        XCTAssertEqual(setup.store.form.agent, "cody")
        XCTAssertTrue(setup.store.canCreate)
        XCTAssertNil(setup.store.createMessage)
    }

    func testAMacWithNoCardIsListedAsNeedingAnUpdateAndIsNotAsked() async throws {
        let setup = try await makeSetup(cards: false)
        setup.store.noteHostsChanged()

        setup.store.open()
        await actSettle()

        XCTAssertEqual(setup.store.hosts.map(\.availability), [.needsUpdating])
        XCTAssertNil(setup.store.host)
        XCTAssertTrue(reads(setup).isEmpty)
        XCTAssertFalse(setup.store.canCreate)
    }

    func testACardNamingItsMacOnlyOnTheEnvelopeCounts() async throws {
        let setup = try await makeSetup(cards: false)

        await deliver(setup, HostedServerMsg(host: "mac-b", msg: .deviceSessionsCard(
            DeviceSessionsCardWire(host: nil, supported: true, gate: .open))))

        XCTAssertEqual(setup.store.hosts.map(\.availability), [.eligible])
    }

    func testTheHostListFollowsCardsAndTheMacsComingAndGoing() async throws {
        let setup = try await makeSetup(satellites: ["air", "mac-b"])
        XCTAssertEqual(setup.store.hosts.map(\.availability), [.eligible, .eligible])

        await deliver(setup, card("air", .switchedOff))
        XCTAssertEqual(setup.store.hosts.map(\.availability), [.switchedOff, .eligible])

        setup.macs.setConnected("mac-b", false)
        setup.store.noteHostsChanged()
        XCTAssertEqual(setup.store.hosts.map(\.availability), [.switchedOff, .away])
    }

    func testNoAnswerToTheReadInTwentySecondsTimesOutAndRetryAsksAgain() async throws {
        let setup = try await makeSetup()
        setup.store.open()
        await actSettle()
        let first = try requestId(setup)

        setup.rig.time.advance(seconds: 19)
        setup.store.checkTimeouts()
        XCTAssertEqual(setup.store.options, .loading)
        setup.rig.time.advance(seconds: 2)
        setup.store.checkTimeouts()
        XCTAssertEqual(setup.store.options, .timedOut)

        setup.store.retry()
        await actSettle()

        XCTAssertEqual(setup.store.options, .loading)
        XCTAssertEqual(reads(setup).count, 2)
        XCTAssertNotEqual(try requestId(setup), first)
        await deliver(setup, choices(try requestId(setup)))
        XCTAssertEqual(setup.store.options, .loaded)
    }

    func testOpeningWithNoConnectionSaysSo() async throws {
        let setup = try await makeSetup(connected: false)

        setup.store.open()
        await actSettle()

        XCTAssertEqual(setup.store.options, .noConnection)
        XCTAssertFalse(setup.store.canCreate)
    }

    func testAnUnreachableMacIsARefusedReadAndAnotherMacsTroubleIsIgnored() async throws {
        let setup = try await makeSetup()
        setup.store.open()
        await actSettle()

        await deliver(setup, HostedServerMsg(host: nil, msg: .hostUnavailable(host: "air", reason: .notConnected)))
        XCTAssertEqual(setup.store.options, .loading)
        await deliver(setup, HostedServerMsg(host: nil, msg: .hostUnavailable(host: "mac-b", reason: .notConnected)))

        guard case .refused(let why) = setup.store.options else {
            return XCTFail("expected refused, was \(setup.store.options)")
        }
        XCTAssertFalse(why.isEmpty)
    }

    func testAGateThatIsNotOpenRefusesWithAReasonAndNothingCanBeCreated() async throws {
        for gate in [NewSessionGate.switchedOff, .notPersonal, .notAccepted, .unknown] {
            let setup = try await makeSetup()
            setup.store.open()
            await actSettle()

            await deliver(setup, choices(try requestId(setup), gate: gate))

            guard case .refused(let why) = setup.store.options else {
                return XCTFail("\(gate): expected refused, was \(setup.store.options)")
            }
            XCTAssertFalse(why.isEmpty, "\(gate)")
            XCTAssertFalse(setup.store.form.isLoaded, "\(gate)")
            XCTAssertFalse(setup.store.canCreate, "\(gate)")
            setup.store.createTapped()
            await actSettle()
            XCTAssertTrue(creates(setup).isEmpty, "\(gate)")
            XCTAssertEqual(setup.rig.authenticator.callCount, 0, "\(gate)")
        }
    }

    // MARK: - Changing Mac: late answers

    func testLateChoicesFromAPreviouslyChosenMacNeverFillTheForm() async throws {
        let setup = try await makeSetup(satellites: ["air", "mac-b"])
        setup.store.open()
        await actSettle()
        XCTAssertEqual(setup.store.host, "air")
        let forAir = try requestId(setup)

        setup.store.selectHost("mac-b")
        await actSettle()
        let forMacB = try requestId(setup)
        XCTAssertEqual(reads(setup).last?["host"] as? String, "mac-b")
        XCTAssertNotEqual(forMacB, forAir)

        await deliver(setup, choices(forAir, host: "air", projects: ["air-only"]))
        await deliver(setup, choices(forAir, host: "mac-b", projects: ["stale"]))
        await deliver(setup, choices(forMacB, host: "air", projects: ["air-only"]))

        XCTAssertFalse(setup.store.form.isLoaded)
        XCTAssertEqual(setup.store.options, .loading)

        await deliver(setup, choices(forMacB, projects: ["blog"]))
        XCTAssertEqual(setup.store.form.projects, ["blog"])
    }

    func testChangingMacClearsTheChoicesAndKeepsTheLabel() async throws {
        let setup = try await ready(satellites: ["air", "mac-b"])
        setup.store.setLabel("Fix login")
        setup.store.pickProject("notes-app")

        setup.store.selectHost("mac-b")
        await actSettle()

        XCTAssertEqual(setup.store.host, "mac-b")
        XCTAssertFalse(setup.store.form.isLoaded)
        XCTAssertEqual(setup.store.form.label, "Fix login")
        XCTAssertFalse(setup.store.canCreate)
    }

    func testClosingTheSheetResetsTheForm() async throws {
        let setup = try await ready()
        setup.store.setLabel("Fix login")

        setup.store.close()

        XCTAssertFalse(setup.store.form.isLoaded)
        XCTAssertEqual(setup.store.form.label, "")
        XCTAssertEqual(setup.store.options, .idle)
        XCTAssertEqual(setup.store.create, .idle)
    }

    // MARK: - Who may create

    func testAnActDeviceWithAPrimaryThatServesActIsAvailable() async throws {
        let setup = try await makeSetup()

        XCTAssertTrue(setup.store.isAvailable)
    }

    func testAViewDeviceOrAPrimaryWithoutActIsNotAvailable() async throws {
        let view = try await makeSetup(tier: .watch)
        XCTAssertFalse(view.store.isAvailable)
        XCTAssertFalse(view.store.canCreate)
        view.store.createTapped()
        await actSettle()
        XCTAssertEqual(view.rig.authenticator.callCount, 0)
        XCTAssertTrue(creates(view).isEmpty)

        let oldPrimary = try await makeSetup(features: [])
        XCTAssertFalse(oldPrimary.store.isAvailable)
    }

    func testAGrantThatEndedSinceTheFormLoadedMakesACreateTapDoNothing() async throws {
        let setup = try await ready()
        setup.rig.feedState(tier: .watch, keyId: setup.rig.keyId)
        await actPump()

        XCTAssertFalse(setup.store.isAvailable)
        setup.store.createTapped()
        await actSettle()

        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
        XCTAssertTrue(creates(setup).isEmpty)
        XCTAssertEqual(setup.store.create, .idle)
    }

    func testAMacThatNoLongerAcceptsThisDeviceGetsNoCreate() async throws {
        let setup = try await ready()
        setup.rig.feedState(tier: .act, keyId: setup.rig.keyId, hostsAccepted: [])
        await actPump()

        setup.store.createTapped()
        await actSettle()

        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
        XCTAssertTrue(creates(setup).isEmpty)
    }

    // MARK: - Face ID

    func testALockedDeviceAsksForFaceIDThenSendsOnce() async throws {
        let setup = try await ready()
        await holdAtFaceID(setup)
        XCTAssertEqual(setup.store.create, .authenticating)
        XCTAssertFalse(setup.store.canCreate)
        XCTAssertTrue(creates(setup).isEmpty, "nothing goes before Face ID passes")

        passFaceID(setup)
        await actEventually("the create is sent") { self.creates(setup).count == 1 }

        XCTAssertEqual(setup.store.create, .sending)
        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
    }

    func testAnUnlockedDeviceIsNotAskedAgain() async throws {
        let setup = try await ready()
        await setup.rig.unlock()

        try await tapAndSend(setup)

        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "only the one that opened the session")
    }

    func testCancellingFaceIDSendsNothingAndKeepsTheForm() async throws {
        let setup = try await ready()
        setup.store.setLabel("Fix login")
        setup.store.pickProject("notes-app")
        let before = setup.store.form
        setup.rig.authenticator.mode = .fail

        setup.store.createTapped()
        await actEventually("Face ID was asked") { setup.rig.authenticator.callCount == 1 }
        await actSettle()

        XCTAssertTrue(creates(setup).isEmpty)
        XCTAssertEqual(setup.store.create, .idle)
        XCTAssertEqual(setup.store.form, before)
        XCTAssertTrue(setup.store.canCreate)
    }

    func testGoingToTheBackgroundWhileFaceIDIsUpSendsNothing() async throws {
        let setup = try await ready()
        await holdAtFaceID(setup)

        setup.rig.session.scenePhaseChanged(to: .background)
        passFaceID(setup)
        await actSettle()

        XCTAssertTrue(creates(setup).isEmpty)
        XCTAssertEqual(setup.store.create, .idle)
    }

    // MARK: - What is sent

    func testAnUntouchedFormSendsNoModelEffortOrLabelAndVerifiesUnderTheDevicesKey() async throws {
        let setup = try await ready()

        let id = try await tapAndSend(setup)

        let frame = try XCTUnwrap(creates(setup).first)
        XCTAssertEqual(Set(frame.keys), ["type", "host", "agent", "project", "model", "effort", "label", "proof"])
        XCTAssertEqual(frame["host"] as? String, "mac-b")
        XCTAssertEqual(frame["agent"] as? String, "cody")
        XCTAssertEqual(frame["project"] as? String, "blog")
        XCTAssertTrue(frame["model"] is NSNull, "the agent has one, but it was left alone")
        XCTAssertTrue(frame["effort"] is NSNull)
        XCTAssertTrue(frame["label"] is NSNull)
        XCTAssertTrue(actIsLowercaseUUIDv4(id))
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        let bytes = try ActProof.actionBytes(
            kind: .sessionCreate, deviceId: setup.rig.credential.deviceId, host: "mac-b",
            tag: ActProof.newSessionTag, actionId: id, createdAtMs: try createdAtMs(frame),
            body: ActProof.sessionCreateBody(agent: "cody", project: "blog", model: nil, effort: nil, label: nil))
        XCTAssertTrue(actVerifies(signature: try XCTUnwrap(proof["sig"] as? String), over: bytes,
                                  publicKeyX963: setup.rig.publicKeyX963))
    }

    func testThePicksAreSentAndSigned() async throws {
        let setup = try await ready()
        setup.store.pickAgent("claudia")
        setup.store.pickProject(nil)
        setup.store.pickModel("sonnet")
        setup.store.pickEffort("low")
        setup.store.setLabel("  Café notes  ")

        let id = try await tapAndSend(setup)

        let frame = try XCTUnwrap(creates(setup).first)
        XCTAssertEqual(frame["agent"] as? String, "claudia")
        XCTAssertTrue(frame["project"] is NSNull, "No codebase")
        XCTAssertEqual(frame["model"] as? String, "sonnet")
        XCTAssertEqual(frame["effort"] as? String, "low")
        XCTAssertEqual(frame["label"] as? String, "Café notes")
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        let bytes = try ActProof.actionBytes(
            kind: .sessionCreate, deviceId: setup.rig.credential.deviceId, host: "mac-b",
            tag: ActProof.newSessionTag, actionId: id, createdAtMs: try createdAtMs(frame),
            body: ActProof.sessionCreateBody(agent: "claudia", project: nil, model: "sonnet", effort: "low",
                                             label: "Café notes"))
        XCTAssertTrue(actVerifies(signature: try XCTUnwrap(proof["sig"] as? String), over: bytes,
                                  publicKeyX963: setup.rig.publicKeyX963))
    }

    // MARK: - One tap, one action

    func testASecondTapWhileFaceIDIsUpSendsOnce() async throws {
        let setup = try await ready()
        await holdAtFaceID(setup)

        setup.store.createTapped()
        passFaceID(setup)
        await actEventually("the create is sent") { !self.creates(setup).isEmpty }
        await actSettle()

        XCTAssertEqual(creates(setup).count, 1)
        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
    }

    func testASecondTapWhileSendingDoesNothing() async throws {
        let setup = try await ready()
        try await tapAndSend(setup)

        setup.store.createTapped()
        await actSettle()

        XCTAssertEqual(creates(setup).count, 1)
        XCTAssertFalse(setup.store.canCreate)
    }

    // MARK: - Success

    func testTheDaemonsSessionStartedAnswerForAFocusAlreadyListedSaysTheNewSessionAtOnce() async throws {
        let setup = try await ready()
        let id = try await tapAndSend(setup)
        var url = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent("tests/fixtures/act/server-device-act-result-session.json")
        var object = try actJSONObject(try Data(contentsOf: url))
        object["action_id"] = id

        // The focus list already has it (its focus_created came first): the answer alone is enough.
        await deliver(setup, ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: object)))

        let value = startedValue(setup)
        XCTAssertEqual(value?.host, "mac-b")
        XCTAssertEqual(value?.tag, "cody-1a2b3c4d")
        XCTAssertEqual(value?.name, "Cody in Blog")
        XCTAssertNil(setup.store.createMessage)
    }

    func testTheNewSessionIsNamedByItsLabelOrAsHavingNoCodebase() async throws {
        let labelled = try await ready()
        labelled.store.setLabel("Fix login")
        await started(labelled, try await tapAndSend(labelled))
        XCTAssertEqual(startedValue(labelled)?.name, "Fix login")

        let bare = try await ready()
        bare.store.pickProject(nil)
        await started(bare, try await tapAndSend(bare))
        XCTAssertEqual(startedValue(bare)?.name, "Cody (no codebase)")
    }

    func testAnAnswerToSomeOtherActionChangesNothing() async throws {
        let setup = try await ready()
        try await tapAndSend(setup)

        await started(setup, "someone-elses-action")
        await result(setup, "someone-elses-action", .refused, reason: .sessionsOff)

        XCTAssertEqual(setup.store.create, .sending)
    }

    func testAStartThatArrivesAfterNoAnswerStillCounts() async throws {
        let setup = try await ready()
        let id = try await makeNoAnswer(setup)

        await started(setup, id)

        XCTAssertEqual(startedValue(setup)?.tag, "cody-1a2b3c4d")
    }

    // MARK: - The answer can overtake the Mac's focus

    private static let startedTag = "cody-1a2b3c4d"

    private var awaited: NewSessionStore.Started {
        NewSessionStore.Started(host: "mac-b", tag: Self.startedTag, name: "Cody in Blog")
    }

    /// A Create answered `session_started` for a focus the phone has not heard of yet.
    private func startedBeforeItsFocus(satellites: [String] = ["mac-b"]) async throws -> Setup {
        let setup = try await ready(satellites: satellites)
        setup.focuses.listsEverything = false
        // `ready` loads the first Mac by name; the create goes to mac-b.
        if setup.store.host != "mac-b" {
            setup.store.selectHost("mac-b")
            await actSettle()
            await deliver(setup, choices(try requestId(setup)))
        }
        await started(setup, try await tapAndSend(setup))
        return setup
    }

    private func focusArrives(_ setup: Setup, host: String = "mac-b", tag: String = startedTag) {
        setup.focuses.add(host, tag)
        setup.store.noteFocusesChanged()
    }

    private func assertHoldsTheForm(_ setup: Setup, _ label: String, file: StaticString = #filePath,
                                    line: UInt = #line) async {
        XCTAssertFalse(setup.store.canCreate, label, file: file, line: line)
        XCTAssertFalse(setup.store.isInFlight, label, file: file, line: line)
        let phase = setup.store.create
        let sent = creates(setup).count
        let asked = setup.rig.authenticator.callCount
        let host = setup.store.host

        setup.store.createTapped()
        setup.store.selectHost("air")
        await actSettle()

        XCTAssertEqual(creates(setup).count, sent, "\(label): no second create", file: file, line: line)
        XCTAssertEqual(setup.rig.authenticator.callCount, asked, label, file: file, line: line)
        XCTAssertEqual(setup.store.host, host, "\(label): the Mac stays", file: file, line: line)
        XCTAssertEqual(setup.store.create, phase, label, file: file, line: line)
    }

    func testASessionStartedBeforeItsFocusIsListedIsSaidOnlyOnceTheFocusArrives() async throws {
        let setup = try await startedBeforeItsFocus()
        XCTAssertEqual(setup.store.create, .waitingForFocus(awaited), "opening the chat now would be refused")
        XCTAssertNil(setup.store.createMessage)

        focusArrives(setup)

        XCTAssertEqual(setup.store.create, .started(awaited))
        XCTAssertNil(setup.store.createMessage)
    }

    func testOnlyTheStartedSessionsOwnFocusOnItsOwnMacEndsTheWait() async throws {
        let setup = try await startedBeforeItsFocus()

        focusArrives(setup, tag: "cody-ffffffff")
        focusArrives(setup, host: "air")

        XCTAssertEqual(setup.store.create, .waitingForFocus(awaited))
    }

    func testWhileWaitingForTheFocusNothingMoreCanBeCreatedAndTheMacCannotBeChanged() async throws {
        let setup = try await startedBeforeItsFocus(satellites: ["air", "mac-b"])

        await assertHoldsTheForm(setup, "waiting")
    }

    func testAFocusThatNeverArrivesSaysWhereToLookAfterFifteenSeconds() async throws {
        let setup = try await startedBeforeItsFocus(satellites: ["air", "mac-b"])

        setup.rig.time.advance(milliseconds: 14_999)
        setup.store.checkTimeouts()
        XCTAssertEqual(setup.store.create, .waitingForFocus(awaited))
        setup.rig.time.advance(milliseconds: 1)
        setup.store.checkTimeouts()

        XCTAssertEqual(setup.store.create, .startedNotListed)
        XCTAssertEqual(setup.store.createMessage, "Started on mac-b. Look for it under Sessions.")
        XCTAssertEqual(setup.store.createMessage, ActCopy.newSessionStartedNotListed(host: "mac-b"))
        await assertHoldsTheForm(setup, "started, not listed")
    }

    func testTheWaitForTheFocusEndsByItselfWithNoViewDrivingIt() async throws {
        let setup = try await startedBeforeItsFocus()

        setup.rig.time.advance(seconds: 16)

        await actEventually("the store gives up on its own") { setup.store.create == .startedNotListed }
    }

    func testAFocusThatArrivesTooLateDoesNotOpenTheSession() async throws {
        let setup = try await startedBeforeItsFocus()
        setup.rig.time.advance(seconds: 16)
        setup.store.checkTimeouts()

        focusArrives(setup)
        setup.store.checkTimeouts()

        XCTAssertEqual(setup.store.create, .startedNotListed)
    }

    func testClosingWhileWaitingForTheFocusForgetsTheWait() async throws {
        let setup = try await startedBeforeItsFocus()

        setup.store.close()
        XCTAssertEqual(setup.store.create, .idle)
        focusArrives(setup)
        setup.rig.time.advance(seconds: 16)
        setup.store.checkTimeouts()

        XCTAssertEqual(setup.store.create, .idle)
    }

    // MARK: - A form that was closed or moved on

    func testClosingWhileSendingIsNotForgottenAndReopeningSaysThereWasNoAnswer() async throws {
        let setup = try await ready()
        let id = try await tapAndSend(setup)
        setup.store.close()

        setup.store.open()
        await actSettle()

        XCTAssertEqual(setup.store.create, .noAnswer)
        XCTAssertEqual(statusReads(setup).last?["action_ids"] as? [String], [id])
        XCTAssertEqual(creates(setup).count, 1)
    }

    func testALateStartDoesNotTakeOverAReopenedForm() async throws {
        let setup = try await ready()
        let id = try await tapAndSend(setup)
        setup.store.close()
        setup.store.open()
        await actSettle()

        await started(setup, id)

        XCTAssertEqual(setup.store.create, .noAnswer)
    }

    func testALateStartFromAnotherMacDoesNotTakeOverTheForm() async throws {
        let setup = try await ready(satellites: ["air", "mac-b"])
        let id = try await makeNoAnswer(setup)
        setup.store.selectHost("mac-b")
        await actSettle()

        await started(setup, id)

        XCTAssertEqual(setup.store.host, "mac-b")
        XCTAssertEqual(setup.store.create, .noAnswer)
    }

    // MARK: - Refusals

    func testEveryRefusalKeepsTheFormAndSaysItsOwnSentence() async throws {
        let reasons: [ActRefusalReason] = [
            .sessionsOff, .choicesChanged, .startFailed, .rateLimited, .notAccepted, .hostUnreachable,
            .egressMetadata, .expired, .unknown,
        ]
        var sentences: [String] = []
        for reason in reasons {
            let setup = try await ready()
            setup.store.setLabel("Fix login")
            setup.store.pickProject("notes-app")
            setup.store.pickModel("sonnet")
            let before = setup.store.form.request
            let id = try await tapAndSend(setup)

            await result(setup, id, .refused, reason: reason)

            XCTAssertEqual(setup.store.create, .refused(reason), "\(reason)")
            XCTAssertEqual(setup.store.form.request, before, "\(reason): the form stays filled")
            XCTAssertFalse((setup.store.createMessage ?? "").isEmpty, "\(reason)")
            sentences.append(setup.store.createMessage ?? "")
        }
        XCTAssertEqual(Set(sentences).count, reasons.count, "\(sentences)")
    }

    func testARefusalWithNoReasonThisBuildKnowsStillSaysSomething() async throws {
        for reason in [ActRefusalReason.revoked, .kindNotAllowed, .badProof, .malformed] {
            let setup = try await ready()
            let id = try await tapAndSend(setup)

            await result(setup, id, .refused, reason: reason)

            XCTAssertEqual(setup.store.create, .refused(reason), "\(reason)")
            XCTAssertFalse((setup.store.createMessage ?? "").isEmpty, "\(reason)")
        }
    }

    func testATapAfterARefusalSignsANewAction() async throws {
        let setup = try await ready()
        let first = try await tapAndSend(setup)
        await result(setup, first, .refused, reason: .startFailed)
        XCTAssertTrue(setup.store.canCreate)

        let second = try await tapAndSend(setup)

        XCTAssertNotEqual(second, first)
    }

    func testChoicesChangedReadsThemAgainAndMarksWhatWentAway() async throws {
        let setup = try await ready()
        setup.store.setLabel("Fix login")
        let first = try await tapAndSend(setup)
        let firstRead = try requestId(setup)

        await result(setup, first, .refused, reason: .choicesChanged)
        await actEventually("the choices are read again") { self.reads(setup).count == 2 }
        XCTAssertNotEqual(try requestId(setup), firstRead)
        await deliver(setup, choices(try requestId(setup), projects: ["notes-app"]))

        XCTAssertEqual(setup.store.form.project, "notes-app")
        XCTAssertEqual(setup.store.form.wentAway, [.project])
        XCTAssertEqual(setup.store.form.agent, "cody")
        XCTAssertEqual(setup.store.form.label, "Fix login")
        XCTAssertEqual(setup.store.create, .refused(.choicesChanged), "the reason is still on screen")
        XCTAssertEqual(creates(setup).count, 1, "nothing is sent again without a tap")

        let second = try await tapAndSend(setup)
        XCTAssertNotEqual(second, first)
        XCTAssertEqual(creates(setup).last?["project"] as? String, "notes-app")
    }

    func testALostCreateIsNoAnswer() async throws {
        let setup = try await ready()
        let id = try await tapAndSend(setup)

        await result(setup, id, .lost, reason: .mayHaveReached)

        XCTAssertEqual(setup.store.create, .noAnswer)
        XCTAssertEqual(setup.store.createMessage, Self.noAnswerLine)
    }

    // MARK: - Silence and reconnecting

    func testAfterEightSecondsItAsksOnceWhereItStandsAndAfterThirtySaysNoAnswer() async throws {
        let setup = try await ready()
        let id = try await tapAndSend(setup)

        setup.rig.time.advance(seconds: 7)
        setup.store.checkTimeouts()
        XCTAssertTrue(statusReads(setup).isEmpty)
        setup.rig.time.advance(seconds: 2)
        setup.store.checkTimeouts()
        setup.store.checkTimeouts()
        XCTAssertEqual(statusReads(setup).count, 1)
        XCTAssertEqual(statusReads(setup).first?["host"] as? String, "mac-b")
        XCTAssertEqual(statusReads(setup).first?["action_ids"] as? [String], [id])
        XCTAssertEqual(setup.store.create, .sending)

        setup.rig.time.advance(seconds: 22)
        setup.store.checkTimeouts()

        XCTAssertEqual(setup.store.create, .noAnswer)
        XCTAssertEqual(setup.store.createMessage, Self.noAnswerLine)
        XCTAssertEqual(creates(setup).count, 1)
    }

    func testAReconnectAsksWhereTheCreateStandsAndSignsNothingNew() async throws {
        let setup = try await ready()
        let id = try await tapAndSend(setup)

        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)
        await actSettle()

        XCTAssertEqual(statusReads(setup).count, 1)
        XCTAssertEqual(statusReads(setup).first?["action_ids"] as? [String], [id])
        XCTAssertEqual(creates(setup).count, 1)
        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
    }

    func testALoadedFormSendsNothingByItself() async throws {
        let setup = try await ready()

        setup.store.checkTimeouts()
        setup.store.didBecomeActive()
        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)
        await actSettle()

        XCTAssertTrue(creates(setup).isEmpty)
        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
    }

    func testAnUnansweredCreateIsNeverSentAgainByAWakeOrTheTimer() async throws {
        let setup = try await ready()
        try await makeNoAnswer(setup)

        setup.store.didBecomeActive()
        setup.rig.time.advance(seconds: 120)
        setup.store.checkTimeouts()
        await actSettle()

        XCTAssertEqual(creates(setup).count, 1)
    }

    func testAMacThatNeverGotItIsSentTheIdenticalActionOnceMore() async throws {
        let setup = try await ready()
        let id = try await tapAndSend(setup)
        setup.rig.time.advance(seconds: 9)
        setup.store.checkTimeouts()

        await result(setup, id, .neverReceived)
        await actEventually("it goes once more") { self.creates(setup).count == 2 }
        await result(setup, id, .neverReceived)
        await actSettle()

        let all = createData(setup)
        XCTAssertEqual(all.count, 2, "once, and no more")
        XCTAssertEqual(all[1], all[0], "the same action id, time and signature")
        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
    }

    func testAMacThatNeverGotAStaleActionIsNotSentItAgain() async throws {
        let setup = try await ready()
        let id = try await tapAndSend(setup)
        setup.rig.time.advance(seconds: 61)

        await result(setup, id, .neverReceived)
        await actSettle()

        XCTAssertEqual(setup.store.create, .notSent)
        XCTAssertEqual(creates(setup).count, 1)
        XCTAssertFalse((setup.store.createMessage ?? "").isEmpty)
    }

    func testALinkGoneByTheTimeFaceIDPassesLeavesItNotSentUntilTheNextTap() async throws {
        let setup = try await ready()
        await holdAtFaceID(setup)
        await setup.rig.setConnected(false)
        passFaceID(setup)
        await actEventually("it is not sent") { setup.store.create == .notSent }
        XCTAssertTrue(creates(setup).isEmpty)
        XCTAssertFalse((setup.store.createMessage ?? "").isEmpty)

        await setup.rig.setConnected(true)
        await actSettle()
        XCTAssertTrue(creates(setup).isEmpty, "a reconnect does not send it")

        try await tapAndSend(setup)
        XCTAssertEqual(creates(setup).count, 1)
    }

    // MARK: - Tapping again

    func testATapOnAnUnansweredCreateWithinSixtySecondsSendsTheSameBytes() async throws {
        let setup = try await ready()
        try await makeNoAnswer(setup)
        setup.rig.time.advance(seconds: 28)     // 59 s after the signature

        try await tapAndSend(setup)

        let all = createData(setup)
        XCTAssertEqual(all.count, 2)
        XCTAssertEqual(all[1], all[0])
    }

    func testATapOnAnUnansweredCreateAfterSixtySecondsSignsANewOne() async throws {
        let setup = try await ready()
        let first = try await makeNoAnswer(setup)
        setup.rig.time.advance(seconds: 30)     // 61 s after the signature

        let second = try await tapAndSend(setup)

        XCTAssertNotEqual(second, first)
        XCTAssertEqual(try createdAtMs(try XCTUnwrap(creates(setup).last)), setup.rig.clock.createdAtMs())
    }

    func testATapWithAChangedRequestSignsANewOne() async throws {
        let setup = try await ready()
        let first = try await makeNoAnswer(setup)
        setup.store.setLabel("Second try")

        let second = try await tapAndSend(setup)

        XCTAssertNotEqual(second, first)
        XCTAssertEqual(creates(setup).last?["label"] as? String, "Second try")
    }

    func testATapForADifferentMacSignsANewOne() async throws {
        let setup = try await ready(satellites: ["air", "mac-b"])
        let first = try await makeNoAnswer(setup)
        setup.store.selectHost("mac-b")
        await actSettle()
        await deliver(setup, choices(try requestId(setup)))

        let second = try await tapAndSend(setup)

        XCTAssertNotEqual(second, first)
        XCTAssertEqual(creates(setup).last?["host"] as? String, "mac-b")
    }

    func testARefusalOfAResentCopyThatSaysNothingOfTheFirstIsStillNoAnswer() async throws {
        for reason in [ActRefusalReason.hostUnreachable, .rateLimited, .expired] {
            let setup = try await ready()
            let id = try await makeNoAnswer(setup)
            try await tapAndSend(setup)

            await result(setup, id, .refused, reason: reason)

            XCTAssertEqual(setup.store.create, .noAnswer, "\(reason)")
            XCTAssertEqual(setup.store.createMessage, Self.noAnswerLine, "\(reason)")
        }
    }

    // MARK: - The last used Mac, and wiping

    func testTheMacACreateWasSentToIsChosenNextTime() async throws {
        let defaults = try makeDefaults()
        let first = try await ready(satellites: ["air", "mac-b"], defaults: defaults)
        first.store.selectHost("mac-b")
        await actSettle()
        await deliver(first, choices(try requestId(first)))
        try await tapAndSend(first)

        let next = try await makeSetup(satellites: ["air", "mac-b"], defaults: defaults)
        next.store.open()

        XCTAssertEqual(next.store.host, "mac-b")
    }

    func testAMacOnlyLookedAtOrCancelledAtFaceIDIsNotRemembered() async throws {
        let defaults = try makeDefaults()
        let first = try await ready(satellites: ["air", "mac-b"], defaults: defaults)
        first.store.selectHost("mac-b")
        await actSettle()
        await deliver(first, choices(try requestId(first)))
        first.rig.authenticator.mode = .fail
        first.store.createTapped()
        await actEventually("Face ID was asked") { first.rig.authenticator.callCount == 1 }
        await actSettle()

        let next = try await makeSetup(satellites: ["air", "mac-b"], defaults: defaults)
        next.store.open()

        XCTAssertEqual(next.store.host, "air")
    }

    func testAWipeForgetsTheFormTheCreateAndTheLastMacAndALateAnswerBringsNothingBack() async throws {
        let defaults = try makeDefaults()
        let setup = try await ready(satellites: ["air", "mac-b"], defaults: defaults)
        setup.store.selectHost("mac-b")
        await actSettle()
        await deliver(setup, choices(try requestId(setup)))
        setup.store.setLabel("Fix login")
        let id = try await tapAndSend(setup)

        setup.store.wipe()
        await started(setup, id)

        XCTAssertEqual(setup.store.create, .idle)
        XCTAssertEqual(setup.store.options, .idle)
        XCTAssertNil(setup.store.host)
        XCTAssertFalse(setup.store.form.isLoaded)
        XCTAssertEqual(setup.store.form.label, "")
        let next = try await makeSetup(satellites: ["air", "mac-b"], defaults: defaults)
        next.store.open()
        XCTAssertEqual(next.store.host, "air")
    }
}
