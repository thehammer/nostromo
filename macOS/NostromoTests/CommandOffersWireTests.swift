import XCTest
import Foundation

// The offered-command wire (`command_offers_v1`): what the daemon pushes (`command_offers`, and the new
// refusal codes of `run_command_refused`) and what this app sends (`command_offers_set_enabled`, and the two
// new shapes of `run_command_start`), against the golden files the daemon's tests pin
// (`tests/fixtures/command_offers/`).
//
//   * Every `command_offers` frame decodes with the exact values the golden file carries, the command byte
//     for byte (indentation included).
//   * A state this app does not know is not live; a missing or garbage state is not live either.
//   * An offer that cannot be matched to a card or has nothing to show (no offer_id, tool_use_id or command)
//     is dropped; an unknown field is ignored; a missing note is nil; a frame without a tag is not decoded.
//   * Running an offer sends NO script (the daemon runs the text it stored), an edited offer is an ordinary
//     typed run that names the offer, and a plain start has no source at all.
//   * Each offer refusal reads as its own plain sentence, never as the generic one.
//   * This app declares `command_offers_ui` (keeping `run_command_ui`) and treats a daemon as able to run
//     offers only when it advertises `command_offers_v1`.

enum CommandOffersWireFixtures {
    static func data(_ name: String, file: StaticString = #filePath) throws -> Data {
        try Data(contentsOf: RunCommandFixtures.repoRoot(file: file)
            .appendingPathComponent("tests/fixtures/command_offers/\(name)"))
    }

    static func object(_ name: String, file: StaticString = #filePath) throws -> [String: Any] {
        try XCTUnwrap(try JSONSerialization.jsonObject(with: try data(name, file: file)) as? [String: Any], name)
    }

    static func allNames(file: StaticString = #filePath) throws -> [String] {
        let dir = RunCommandFixtures.repoRoot(file: file).appendingPathComponent("tests/fixtures/command_offers")
        return try FileManager.default.contentsOfDirectory(atPath: dir.path).filter { $0.hasSuffix(".json") }.sorted()
    }
}

final class CommandOffersWireTests: XCTestCase {

    private let offerId = "3f6c2a1e-5b7d-4c8e-9a0f-1d2e3c4b5a69"
    private let refusalNames = ["frame-run-command-refused-offer-changed.json",
                                "frame-run-command-refused-offer-needs-review.json",
                                "frame-run-command-refused-offer-not-live.json",
                                "frame-run-command-refused-offer-too-new.json",
                                "frame-run-command-refused-offer-wrong-gesture.json"]

    private func fixture(_ name: String) throws -> Data { try CommandOffersWireFixtures.data(name) }

    private func jsonObject(_ data: Data) throws -> [String: Any] {
        try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])
    }

    private func date(_ iso: String) throws -> Date {
        try XCTUnwrap(ISO8601DateFormatter().date(from: iso), iso)
    }

    private func offersFrame(_ name: String) throws -> CommandOffersFrame {
        try XCTUnwrap(CommandOffersFrame.decode(raw: try fixture(name)), "\(name) did not decode")
    }

    /// The live fixture with `change` applied to its one offer.
    private func liveFrame(editingOffer change: (inout [String: Any]) -> Void) throws -> Data {
        var object = try CommandOffersWireFixtures.object("frame-command-offers-live.json")
        var offers = try XCTUnwrap(object["offers"] as? [[String: Any]])
        change(&offers[0])
        object["offers"] = offers
        return try JSONSerialization.data(withJSONObject: object)
    }

    private func decodedMessage(_ raw: Data) throws -> ServerMsg {
        let object = try jsonObject(raw)
        return NostromodClient(socketPath: "/dev/null").decode(type_: try XCTUnwrap(object["type"] as? String),
                                                               json: object, raw: raw)
    }

    // MARK: The command_offers frame

    func testTheLiveFrameDecodesEveryFieldOfItsOffer() throws {
        let frame = try offersFrame("frame-command-offers-live.json")

        XCTAssertEqual(frame.tag, "cody-fixture")
        XCTAssertEqual(frame.offers.count, 1)
        let offer = try XCTUnwrap(frame.offers.first)
        XCTAssertEqual(offer.offerId, offerId)
        XCTAssertEqual(offer.toolUseId, "toolu_01AbCdEf")
        XCTAssertEqual(offer.note, "what changed")
        XCTAssertEqual(offer.agent, "cody")
        XCTAssertEqual(offer.cwd, "/Users/example/Code/project")
        XCTAssertEqual(offer.state, .live)
        XCTAssertTrue(offer.state.isLive)
        XCTAssertEqual(offer.offeredAt, try date("2026-12-02T15:04:05Z"))
        XCTAssertEqual(offer.runnableAfter, try date("2026-12-02T15:04:06Z"))
        XCTAssertEqual(offer.expiresAt, try date("2026-12-02T23:59:59Z"))
    }

    func testAnOffersCommandIsKeptByteForByteIncludingItsIndentation() throws {
        let offer = try XCTUnwrap(try offersFrame("frame-command-offers-live.json").offers.first)

        XCTAssertEqual(offer.command, "git status\n    git log -3")
        XCTAssertTrue(RunViews.sameBytes(offer.command, "git status\n    git log -3"),
                      "the command must reach the card exactly as the daemon stored it")
    }

    func testAnOfferThePanelCannotRunHereDecodesWithThatState() throws {
        let frame = try offersFrame("frame-command-offers-not-runnable-here.json")

        XCTAssertEqual(frame.tag, "cody-fixture")
        let offer = try XCTUnwrap(frame.offers.first)
        XCTAssertEqual(offer.offerId, "8a9b0c1d-2e3f-4a5b-8c7d-6e5f4a3b2c1d")
        XCTAssertEqual(offer.toolUseId, "toolu_02GhIjKl")
        XCTAssertEqual(offer.command, "ls -la")
        XCTAssertEqual(offer.agent, "cody-fixture")
        XCTAssertEqual(offer.cwd, "/Users/example")
        XCTAssertEqual(offer.state, .notRunnableHere)
        XCTAssertFalse(offer.state.isLive)
    }

    func testAnEmptyListDecodesToAFrameWithNoOffers() throws {
        let frame = try offersFrame("frame-command-offers-empty.json")

        XCTAssertEqual(frame.tag, "cody-fixture")
        XCTAssertTrue(frame.offers.isEmpty, "an empty list is a real frame: it clears the focus")
    }

    func testEveryStateNameDecodesToItsState() throws {
        let cases: [(String, CommandOfferState)] = [
            ("live", .live), ("expired_session", .expiredSession), ("expired", .expired), ("replaced", .replaced),
            ("not_runnable_here", .notRunnableHere), ("disabled", .disabled),
        ]
        for (wire, state) in cases {
            let raw = try liveFrame { $0["state"] = wire }
            let offer = try XCTUnwrap(CommandOffersFrame.decode(raw: raw)?.offers.first, wire)
            XCTAssertEqual(offer.state, state, wire)
            XCTAssertEqual(offer.state.isLive, wire == "live", "only live can run: \(wire)")
        }
    }

    func testAStateThisAppDoesNotKnowIsUnknownAndNotLive() throws {
        let raw = try liveFrame { $0["state"] = "quantum_superposition" }
        let offer = try XCTUnwrap(CommandOffersFrame.decode(raw: raw)?.offers.first)

        XCTAssertEqual(offer.state, .unknown("quantum_superposition"))
        XCTAssertFalse(offer.state.isLive)
    }

    func testAMissingOrGarbageStateIsUnknownAndNotLive() throws {
        let missing = try liveFrame { $0["state"] = nil }
        let number = try liveFrame { $0["state"] = 42 }
        let null = try liveFrame { $0["state"] = NSNull() }
        let empty = try liveFrame { $0["state"] = "" }
        for (label, raw) in [("missing", missing), ("number", number), ("null", null), ("empty", empty)] {
            let offer = try XCTUnwrap(CommandOffersFrame.decode(raw: raw)?.offers.first, label)
            guard case .unknown = offer.state else { return XCTFail("\(label) decoded as \(offer.state)") }
            XCTAssertFalse(offer.state.isLive, label)
        }
    }

    func testAnOfferWithoutAnIdAToolUseIdOrACommandIsDropped() throws {
        for key in ["offer_id", "tool_use_id", "command"] {
            let raw = try liveFrame { $0[key] = nil }
            let frame = try XCTUnwrap(CommandOffersFrame.decode(raw: raw), "the frame itself still decodes without \(key)")
            XCTAssertEqual(frame.tag, "cody-fixture", key)
            XCTAssertTrue(frame.offers.isEmpty, "an offer without \(key) must be dropped: \(frame.offers)")
        }
    }

    func testADroppedOfferDoesNotTakeItsNeighboursWithIt() throws {
        var object = try CommandOffersWireFixtures.object("frame-command-offers-live.json")
        let good = try XCTUnwrap((object["offers"] as? [[String: Any]])?.first)
        var broken = good
        broken["tool_use_id"] = nil
        var second = good
        second["offer_id"] = "second-offer"
        second["tool_use_id"] = "toolu_second"
        object["offers"] = [good, broken, second]

        let frame = try XCTUnwrap(CommandOffersFrame.decode(raw: try JSONSerialization.data(withJSONObject: object)))

        XCTAssertEqual(frame.offers.map(\.offerId), [offerId, "second-offer"], "order kept, the broken one gone")
    }

    func testAMissingNoteIsNil() throws {
        let withoutNote = try liveFrame { $0["note"] = nil }
        XCTAssertNil(try XCTUnwrap(CommandOffersFrame.decode(raw: withoutNote)?.offers.first).note)
        XCTAssertNil(try XCTUnwrap(try offersFrame("frame-command-offers-not-runnable-here.json").offers.first).note)
    }

    /// `value` with a field this app has never heard of added to it and to every object inside it.
    private func addingFutureFields(_ value: Any) -> Any {
        if let array = value as? [Any] { return array.map(addingFutureFields) }
        guard var dict = value as? [String: Any] else { return value }
        for (key, inner) in dict { dict[key] = addingFutureFields(inner) }
        dict["a_field_from_the_future"] = ["nested": [1, 2, 3]]
        return dict
    }

    func testUnknownExtraFieldsAreIgnored() throws {
        for name in ["frame-command-offers-live.json", "frame-command-offers-not-runnable-here.json",
                     "frame-command-offers-empty.json"] {
            let extended = try JSONSerialization.data(
                withJSONObject: addingFutureFields(try CommandOffersWireFixtures.object(name)))

            XCTAssertNotNil(CommandOffersFrame.decode(raw: extended), name)
            XCTAssertEqual(CommandOffersFrame.decode(raw: extended), try offersFrame(name), name)
        }
    }

    func testAFrameWithoutATagIsNotDecoded() throws {
        var object = try CommandOffersWireFixtures.object("frame-command-offers-live.json")
        object["tag"] = nil
        let raw = try JSONSerialization.data(withJSONObject: object)

        XCTAssertNil(CommandOffersFrame.decode(raw: raw))
        if case .commandOffers = try decodedMessage(raw) { XCTFail("a frame with no focus must not reach the store") }
    }

    func testAFrameThatIsNotAJSONObjectIsNotDecoded() {
        for raw in [Data(), Data("not json".utf8), Data("[]".utf8), Data("42".utf8), Data("{}".utf8),
                    Data("{\"type\":".utf8)] {
            XCTAssertNil(CommandOffersFrame.decode(raw: raw), String(decoding: raw, as: UTF8.self))
        }
    }

    func testTheClientTurnsEveryCommandOffersFrameIntoAServerMessage() throws {
        let names = try CommandOffersWireFixtures.allNames().filter { $0.hasPrefix("frame-command-offers-") }
        XCTAssertEqual(names.count, 3, "a new golden frame needs a test here")
        for name in names {
            let message = try decodedMessage(try fixture(name))

            guard case .commandOffers(let decoded) = message else { return XCTFail("\(name) decoded as \(message)") }
            XCTAssertEqual(decoded, try offersFrame(name), name)
        }
    }

    // MARK: Client frames

    func testTheOperatorSwitchEncodesToTheGoldenFrame() throws {
        let golden = try CommandOffersWireFixtures.object("client-command-offers-set-enabled.json")
        let encoded = try jsonObject(try XCTUnwrap(CommandOffersClientMessage.setEnabled(false).encoded()))

        XCTAssertEqual(NSDictionary(dictionary: encoded), NSDictionary(dictionary: golden))
        XCTAssertEqual(CommandOffersClientMessage.setEnabled(false).wireType, "command_offers_set_enabled")
    }

    func testTheOperatorSwitchCarriesItsValueBothWays() throws {
        for on in [true, false] {
            let encoded = try jsonObject(try XCTUnwrap(CommandOffersClientMessage.setEnabled(on).encoded()))
            XCTAssertEqual(encoded["type"] as? String, "command_offers_set_enabled")
            XCTAssertEqual(encoded["enabled"] as? Bool, on)
            XCTAssertEqual(Set(encoded.keys), ["type", "enabled"])
        }
    }

    func testRunningAnOfferSendsTheOfferAndItsHashAndNoScript() throws {
        let golden = try CommandOffersWireFixtures.object("client-run-command-start-offer.json")
        let message = RunCommandClientMessage.startOffer(
            clientRequestId: "req-offer-1", tag: "cody-fixture", offerId: offerId,
            sha256: "4f8b42c22dd3729b519ba6f68d2da7cc5b2d606d05daed5ad5128cc03e6c6358", gesture: .cmdRun)
        let encoded = try jsonObject(try XCTUnwrap(message.encoded()))

        XCTAssertEqual(message.wireType, "run_command_start")
        XCTAssertNil(encoded["script"], "no second text for the daemon to mistake for the command")
        // The golden file carries a script because the daemon ignores it: everything else must match it.
        XCTAssertEqual(Set(encoded.keys), Set(golden.keys).subtracting(["script"]))
        for key in encoded.keys {
            XCTAssertEqual(NSDictionary(dictionary: [key: encoded[key]!]), NSDictionary(dictionary: [key: golden[key]!]), key)
        }
        let source = try XCTUnwrap(encoded["source"] as? [String: Any])
        XCTAssertEqual(source["kind"] as? String, "offer")
        XCTAssertEqual(source["offer_id"] as? String, offerId)
        XCTAssertEqual(source["sha256"] as? String, "4f8b42c22dd3729b519ba6f68d2da7cc5b2d606d05daed5ad5128cc03e6c6358")
        XCTAssertEqual(encoded["gesture"] as? String, "cmd_run")
    }

    func testAnEditedOfferEncodesToTheGoldenFrame() throws {
        let golden = try CommandOffersWireFixtures.object("client-run-command-start-edited.json")
        let message = RunCommandClientMessage.startEdited(
            clientRequestId: "req-offer-2", tag: "cody-fixture", script: "git status --short",
            cwd: "/Users/example/Code/project", gesture: .shiftReview, editedFromOffer: offerId)
        let encoded = try jsonObject(try XCTUnwrap(message.encoded()))

        XCTAssertEqual(message.wireType, "run_command_start")
        XCTAssertEqual(Set(encoded.keys), Set(golden.keys))
        XCTAssertEqual(NSDictionary(dictionary: encoded), NSDictionary(dictionary: golden))
        XCTAssertEqual(encoded["gesture"] as? String, "shift_review")
        XCTAssertEqual(encoded["script"] as? String, "git status --short")
        XCTAssertEqual(encoded["cwd"] as? String, "/Users/example/Code/project")
        let source = try XCTUnwrap(encoded["source"] as? [String: Any])
        XCTAssertEqual(source["kind"] as? String, "typed")
        XCTAssertEqual(source["edited_from_offer"] as? String, offerId)
        XCTAssertEqual(Set(source.keys), ["kind", "edited_from_offer"])
    }

    func testAnEditedOfferGoesOutByteForByteAndMayOmitTheWorkingDirectory() throws {
        let script = "echo one\n\n  indented\t\n"
        let message = RunCommandClientMessage.startEdited(clientRequestId: "r", tag: "t", script: script, cwd: nil,
                                                          gesture: .shiftReview, editedFromOffer: offerId)
        let encoded = try jsonObject(try XCTUnwrap(message.encoded()))

        XCTAssertTrue(RunViews.sameBytes(try XCTUnwrap(encoded["script"] as? String), script))
        XCTAssertNil(encoded["cwd"])
    }

    func testAPlainStartStillHasNoSource() throws {
        let encoded = try jsonObject(try XCTUnwrap(
            RunCommandClientMessage.start(clientRequestId: "r", tag: "t", script: "pwd", cwd: nil, gesture: .modal).encoded()))

        XCTAssertNil(encoded["source"], "a typed run says nothing about offers")
        XCTAssertEqual(encoded["script"] as? String, "pwd")
    }

    // MARK: Refusals

    func testEachOfferRefusalDecodesAsARefusalWithItsCode() throws {
        let expected = ["frame-run-command-refused-offer-changed.json": "offer_changed",
                        "frame-run-command-refused-offer-needs-review.json": "offer_needs_review",
                        "frame-run-command-refused-offer-not-live.json": "offer_not_live",
                        "frame-run-command-refused-offer-too-new.json": "offer_too_new",
                        "frame-run-command-refused-offer-wrong-gesture.json": "offer_wrong_gesture"]
        let names = try CommandOffersWireFixtures.allNames().filter { $0.hasPrefix("frame-run-command-refused-") }
        XCTAssertEqual(Set(names), Set(expected.keys), "a new refusal fixture needs a test here")

        for (name, code) in expected {
            let object = try CommandOffersWireFixtures.object(name)
            let type = try XCTUnwrap(object["type"] as? String)
            XCTAssertEqual(type, "run_command_refused", name)
            guard case .refused(let refusal) = try XCTUnwrap(RunCommandFrame.decode(type: type, raw: try fixture(name)), name) else {
                return XCTFail("\(name) is not a refusal")
            }
            XCTAssertEqual(refusal.code, code, name)
            XCTAssertEqual(refusal.clientRequestId, "req-offer-1", name)

            // And through the client, as the app receives it.
            guard case .runCommand(.refused(let viaClient)) = try decodedMessage(try fixture(name)) else {
                return XCTFail("\(name) did not arrive as a run_command refusal")
            }
            XCTAssertEqual(viaClient, refusal, name)
        }
    }

    private func sentence(_ code: String) -> String {
        RunCommandRefusalText.sentence(for: RunCommandRefusedWire(clientRequestId: "r", code: code, detail: ""))
    }

    func testEachOfferRefusalReadsAsItsOwnPlainSentence() {
        let codes = ["offer_not_live", "offer_wrong_gesture", "offer_needs_review", "offer_too_new", "offer_changed"]
        let generic = sentence("a_code_from_the_future")
        let sentences = codes.map(sentence)

        for (code, text) in zip(codes, sentences) {
            XCTAssertFalse(text.isEmpty, code)
            XCTAssertNotEqual(text, generic, "\(code) must not fall through to the generic sentence")
            XCTAssertFalse(text.contains("_"), "\(code) reads as plain words, not as a code: \(text)")
            XCTAssertFalse(text.contains("offer_"), text)
        }
        XCTAssertEqual(Set(sentences).count, codes.count, "two refusals say the same thing: \(sentences)")
    }

    func testAnOfferRefusalIsWordedByTheAppNotByTheDaemonsDetail() throws {
        for name in refusalNames {
            guard case .refused(let refusal) = try XCTUnwrap(
                RunCommandFrame.decode(type: "run_command_refused", raw: try fixture(name))) else { return XCTFail(name) }
            XCTAssertFalse(RunCommandRefusalText.sentence(for: refusal).isEmpty, name)
            XCTAssertEqual(RunCommandRefusalText.sentence(for: refusal), sentence(refusal.code),
                           "\(name): the wording must not depend on text from the peer")
        }
    }

    // MARK: Capability and feature

    func testThisAppDeclaresTheOfferedCommandsCapabilityAndStillRunCommand() {
        XCTAssertTrue(NostromodClient.operatorCapabilities.contains("command_offers_ui"),
                      "without command_offers_ui the daemon sends no offers")
        XCTAssertTrue(NostromodClient.operatorCapabilities.contains("run_command_ui"),
                      "running an offer also needs run_command_ui")
    }

    func testOffersAreSupportedOnlyWhenTheDaemonListsItsFeature() {
        XCTAssertTrue(NostromodClient.supportsCommandOffers(features: ["command_offers_v1"]))
        XCTAssertTrue(NostromodClient.supportsCommandOffers(features: ["tasks", "command_offers_v1", "run_command_v1"]))
        XCTAssertFalse(NostromodClient.supportsCommandOffers(features: nil), "no welcome yet")
        XCTAssertFalse(NostromodClient.supportsCommandOffers(features: []))
        XCTAssertFalse(NostromodClient.supportsCommandOffers(features: ["tasks", "run_command_v1"]))
        XCTAssertFalse(NostromodClient.supportsCommandOffers(features: ["command_offers_v2", "command_offers", "COMMAND_OFFERS_V1"]),
                       "only the exact feature name counts")
    }

    func testAClientReportsWhetherItsDaemonAdvertisedOfferedCommands() {
        let client = NostromodClient(socketPath: "/dev/null")

        client.setAdvertisedFeaturesForTesting(["command_offers_v1"])
        XCTAssertTrue(client.daemonAdvertisesCommandOffers)

        client.setAdvertisedFeaturesForTesting(["run_command_v1"])
        XCTAssertFalse(client.daemonAdvertisesCommandOffers)

        client.setAdvertisedFeaturesForTesting([])
        XCTAssertFalse(client.daemonAdvertisesCommandOffers)
    }
}
