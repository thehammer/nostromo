// NostromoKit — ApprovalCardTests.swift
//
// The phone's approval card: what a `session_approval_card` says, the digest the phone computes from
// what it DREW (never the frame's), and when Allow may be offered. What these guard:
//   * every card, gate and result golden the daemon wrote decodes to its own case, extras included;
//     an older daemon (no `approvals` field) is an unknown gate, never an open one;
//   * the digest the phone computes from the rendered lines equals the daemon's, byte for byte, for
//     every digest golden (hidden characters, heredoc, edit, non-ASCII, text omitted, plain, extras,
//     protected target);
//   * a `protected_target` card says which protected location it touches, from a closed list of names,
//     is never allowable, and the name is not part of the digest;
//   * a card whose text was changed in one character, or whose hidden character was swapped for plain
//     text, no longer has the digest it claims: it can be denied, never allowed;
//   * Allow is offered only for a card that is open, not deny-only, whole, checkable, free of hidden
//     characters and still within its deadline; each reason it is not offered has its words;
//   * through `HostedChatStore`: cards are oldest first, a decided stall takes its card away, a re-sent
//     card replaces its old one, the attach asks for cards only when the device holds Act, and the
//     approvals gate is stored (unknown for an older daemon).

import XCTest
import CryptoKit
@testable import NostromoKit

// MARK: - Shared fixture helpers (also used by the other approval tests)

enum ApprovalCardFixtures {

    static let digestNames = ["rlo", "heredoc", "edit", "non-ascii", "text-omitted", "plain-bash", "bash-extras",
                              "protected-target"]

    /// A file of `tests/fixtures/act/`, found from the calling file's path (five levels up is the repository root).
    static func data(_ file: String, from filePath: String = #filePath) throws -> Data {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent("tests/fixtures/act", isDirectory: true).appendingPathComponent(file)
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw ActFixtureError.missing
        }
        return try Data(contentsOf: url)
    }

    static func object(_ file: String) throws -> [String: Any] {
        try actJSONObject(try data(file))
    }

    static func digestGolden(_ name: String) throws -> [String: Any] {
        try object("approval-card-digest-\(name).json")
    }

    /// The inner `card` object of a digest golden.
    static func card(_ name: String) throws -> [String: Any] {
        let golden = try digestGolden(name)
        return try XCTUnwrap(golden["card"] as? [String: Any])
    }

    /// The `session_approval_card` frame around a card object.
    static func frameData(_ card: [String: Any], tag: String = "cody-1", host: String = "kobe") throws -> Data {
        let frame: [String: Any] = ["type": "session_approval_card", "tag": tag, "host": host, "card": card]
        return try JSONSerialization.data(withJSONObject: frame)
    }

    static func wire(_ card: [String: Any]) throws -> ApprovalCardWire {
        let frame = ServerMsg.decodeHosted(from: try frameData(card))
        guard case .sessionApprovalCard(_, let wire) = frame.msg else {
            XCTFail("the card did not decode as a session_approval_card")
            throw ActFixtureError.missing
        }
        return wire
    }

    static func model(_ card: [String: Any], gate: ApprovalsGate = .open, host: String = "kobe") throws -> ApprovalCardModel {
        ApprovalCardModel(card: try wire(card), gate: gate, host: host)
    }

    static func model(named name: String, gate: ApprovalsGate = .open, host: String = "kobe") throws -> ApprovalCardModel {
        try model(try card(name), gate: gate, host: host)
    }

    /// The card with its `card_digest` set to the digest the phone computes for it, so the only thing
    /// that can keep Allow off is something other than a digest mismatch.
    static func consistent(_ card: [String: Any]) throws -> [String: Any] {
        var fixed = card
        fixed["card_digest"] = try model(card).localDigest
        return fixed
    }

    /// The card with its display lines edited.
    static func editingLines(_ card: [String: Any], _ edit: (inout [[String: Any]]) -> Void) -> [String: Any] {
        var card = card
        var display = (card["display"] as? [String: Any]) ?? [:]
        var lines = (display["lines"] as? [[String: Any]]) ?? []
        edit(&lines)
        display["lines"] = lines
        card["display"] = display
        return card
    }
}

// MARK: - Tests

final class ApprovalCardTests: XCTestCase {

    /// A moment inside the goldens' lifetime (created 1733400000000, deadline 1733400900000).
    private let insideLifetimeMs: UInt64 = 1_733_400_001_000

    private func base64(_ data: Data) -> String { String(decoding: data, as: UTF8.self) }

    // MARK: - The goldens decode

    func testTheServerCardGoldenDecodesToACardForItsFocus() throws {
        let data = try ApprovalCardFixtures.data("server-session-approval-card.json")
        let frame = ServerMsg.decodeHosted(from: data)

        XCTAssertFalse(actIsUnknown(frame.msg))
        XCTAssertEqual(frame.host, "kobe")
        guard case .sessionApprovalCard(let tag, let card) = frame.msg else { return XCTFail("not a card") }
        XCTAssertEqual(tag, "cody-1")
        XCTAssertEqual(card.cardId, "G5X3W8X4UJph3MYy9hcCffQ4X15WKTlA7eq5Llb_vkc")
        XCTAssertEqual(card.stallId, "G5X3W8X4UJph3MYy")
        XCTAssertEqual(card.nonce, "AAECAwQFBgcICQoLDA0ODw")
        XCTAssertEqual(card.cardDigest, "6NXjSPaS0aE4SuoZtZCJ0gQ6hCM6xiV_emjjUgPnRVE")
        XCTAssertEqual(card.agentName, "Cody")
        XCTAssertEqual(card.toolName, "Bash")
        XCTAssertEqual(card.displayName, "Bash")
        XCTAssertEqual(card.toolKind, "bash")
        XCTAssertFalse(card.textOmitted)
        XCTAssertTrue(card.extras.isEmpty)
        XCTAssertEqual(card.cwd, "/Users/rivera/Code/blog")
        XCTAssertEqual(card.reasonKind, "ask_rule")
        XCTAssertEqual(card.description, "List the files")
        XCTAssertEqual(card.createdAtMs, 1_733_400_000_000)
        XCTAssertEqual(card.deadlineAtMs, 1_733_400_900_000)
        XCTAssertNil(card.denyOnly)
    }

    func testTheServerCardGoldenIsACardThePhoneCanAllow() throws {
        let frame = ServerMsg.decodeHosted(from: try ApprovalCardFixtures.data("server-session-approval-card.json"))
        guard case .sessionApprovalCard(_, let card) = frame.msg else { return XCTFail("not a card") }

        let model = ApprovalCardModel(card: card, gate: .open, host: "kobe")

        XCTAssertTrue(model.digestMatches, "the phone reproduces the host's digest of the golden card")
        XCTAssertTrue(model.allowAvailable(atMs: insideLifetimeMs))
        XCTAssertFalse(model.isDenyOnly)
        XCTAssertNil(model.denyOnlyText)
    }

    func testACardCarriesItsExtraFieldsAsTheyWereSent() throws {
        let card = try ApprovalCardFixtures.wire(try ApprovalCardFixtures.card("bash-extras"))

        XCTAssertEqual(card.extras, [ApprovalCardExtra(name: "run_in_background", value: "true"),
                                     ApprovalCardExtra(name: "timeout", value: "120000")])
        let model = ApprovalCardModel(card: card, gate: .open, host: "kobe")
        XCTAssertEqual(model.extraLines, ["run_in_background: true", "timeout: 120000"])
    }

    func testEveryApprovalsGateFrameDecodesToItsGate() throws {
        let data = try ApprovalCardFixtures.data("server-session-device-gate-approvals.json")
        let items = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [[String: Any]])
        XCTAssertEqual(items.count, 5)

        var gates: [ApprovalsGate] = []
        var opens: [Bool] = []
        for item in items {
            let frame = ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: item))
            XCTAssertEqual(frame.host, "kobe")
            guard case .sessionDeviceGate(let tag, let open, let approvals, _) = frame.msg else {
                XCTFail("a gate frame decoded as something else")
                continue
            }
            XCTAssertEqual(tag, "cody-1")
            gates.append(approvals)
            opens.append(open)
        }

        XCTAssertEqual(gates, [.open, .switchedOff, .notAccepted, .focusClosed, .unknown],
                       "no `approvals` field (an older daemon) is unknown, never open")
        XCTAssertEqual(opens, [true, true, true, false, true])
    }

    func testAGateValueThisBuildDoesNotKnowIsNeverOpen() throws {
        var item = try XCTUnwrap(JSONSerialization.jsonObject(
            with: try ApprovalCardFixtures.data("server-session-device-gate-approvals.json")) as? [[String: Any]]).first ?? [:]
        item["approvals"] = "open_on_tuesdays"

        let frame = ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: item))

        guard case .sessionDeviceGate(_, _, let approvals, _) = frame.msg else { return XCTFail("not a gate") }
        XCTAssertEqual(approvals, .unknown)
    }

    func testACardWithoutOptionalFieldsStillDecodesAndAnUnknownDenyOnlyIsDenyOnly() throws {
        var card = try ApprovalCardFixtures.card("plain-bash")
        card.removeValue(forKey: "extras")
        card.removeValue(forKey: "text_omitted")
        card["deny_only"] = "a_reason_from_a_newer_daemon"

        let wire = try ApprovalCardFixtures.wire(card)

        XCTAssertTrue(wire.extras.isEmpty)
        XCTAssertFalse(wire.textOmitted)
        XCTAssertEqual(wire.denyOnly, .unknown)
    }

    func testACardMissingItsIdIsAnUnknownFrameNotACrash() throws {
        var card = try ApprovalCardFixtures.card("plain-bash")
        card.removeValue(forKey: "card_id")

        let frame = ServerMsg.decodeHosted(from: try ApprovalCardFixtures.frameData(card))

        XCTAssertTrue(actIsUnknown(frame.msg))
    }

    // MARK: - The digest

    func testThePhoneReproducesEveryDigestGoldenByteForByte() throws {
        for name in ApprovalCardFixtures.digestNames {
            let golden = try ApprovalCardFixtures.digestGolden(name)
            let expectedDigest = try XCTUnwrap(golden["digest"] as? String, name)
            let expectedBytes = try XCTUnwrap(actBase64urlDecode(try XCTUnwrap(golden["bytes_b64"] as? String, name)), name)
            let model = try ApprovalCardFixtures.model(named: name)

            let bytes = ApprovalCardDigest.bytes(
                cardId: model.card.cardId, nonce: model.card.nonce, createdAtMs: model.card.createdAtMs,
                toolName: model.card.toolName, cwd: model.card.cwd, textOmitted: model.card.textOmitted,
                lines: model.lines, extras: model.card.extras)

            XCTAssertEqual(String(decoding: bytes, as: UTF8.self), String(decoding: expectedBytes, as: UTF8.self),
                           "\(name): the bytes that are hashed")
            XCTAssertEqual(bytes, expectedBytes, "\(name): the bytes that are hashed, exactly")
            XCTAssertEqual(ApprovalCardDigest.digest(of: expectedBytes), expectedDigest, "\(name): the digest of the golden bytes")
            XCTAssertEqual(model.localDigest, expectedDigest, "\(name): the phone's own digest")
            XCTAssertEqual(model.card.cardDigest, expectedDigest, "\(name): the card's claim")
            XCTAssertTrue(model.digestMatches, name)
        }
    }

    func testAHiddenCharacterIsHashedAsItsCodePointNotItsToken() throws {
        let model = try ApprovalCardFixtures.model(named: "rlo")

        XCTAssertEqual(model.invisibleRunCount, 1)
        XCTAssertEqual(model.lines.first?.text, "echo a\u{27E8}U+202E RLO\u{27E9}b", "the card shows the token")
        let bytes = ApprovalCardDigest.bytes(
            cardId: model.card.cardId, nonce: model.card.nonce, createdAtMs: model.card.createdAtMs,
            toolName: model.card.toolName, cwd: model.card.cwd, textOmitted: model.card.textOmitted,
            lines: model.lines, extras: model.card.extras)
        XCTAssertTrue(String(decoding: bytes, as: UTF8.self).contains("echo a\u{202E}b"), "the digest holds the character itself")
    }

    func testAHeredocCardKeepsEveryLineAndItsContinuationFlag() throws {
        let model = try ApprovalCardFixtures.model(named: "heredoc")

        XCTAssertEqual(model.lines.count, 5)
        XCTAssertEqual(model.lines.map(\.cont), [false, false, false, false, true])
        XCTAssertTrue(model.roundTripOK)
    }

    func testATextOmittedCardHasNoLinesAndIsDenyOnlyForBeingTooLong() throws {
        let model = try ApprovalCardFixtures.model(named: "text-omitted")

        XCTAssertTrue(model.lines.isEmpty)
        XCTAssertTrue(model.card.textOmitted)
        XCTAssertEqual(model.card.denyOnly, .tooLong)
        XCTAssertEqual(model.denyOnlyText, "Too long to check here: Allow it on kobe")
        XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs))
    }

    func testTheDigestCoversEveryFieldTheHostSigns() throws {
        let original = try ApprovalCardFixtures.model(named: "bash-extras").localDigest
        let edits: [(String, (inout [String: Any]) -> Void)] = [
            ("card_id", { $0["card_id"] = "another-card" }),
            ("nonce", { $0["nonce"] = "AAECAwQFBgcICQoLDA0ODx" }),
            ("created_at_ms", { $0["created_at_ms"] = UInt64(1_733_400_000_001) }),
            ("tool_name", { $0["tool_name"] = "Write" }),
            ("cwd", { $0["cwd"] = "/Users/rivera/Code/other" }),
            ("text_omitted", { $0["text_omitted"] = true }),
            ("an extra's value", { $0["extras"] = [["name": "run_in_background", "value": "false"],
                                                   ["name": "timeout", "value": "120000"]] }),
            ("an extra removed", { $0["extras"] = [["name": "timeout", "value": "120000"]] }),
        ]

        for (what, edit) in edits {
            var card = try ApprovalCardFixtures.card("bash-extras")
            edit(&card)
            let digest = try ApprovalCardFixtures.model(card).localDigest
            XCTAssertNotEqual(digest, original, "changing \(what) changes the digest")
        }
    }

    // MARK: - Tampering

    func testChangingOneDisplayedCharacterMakesTheCardUnallowable() throws {
        let golden = try ApprovalCardFixtures.card("plain-bash")
        let tampered = ApprovalCardFixtures.editingLines(golden) {
            $0[0]["segments"] = [["kind": "plain", "text": "ls -lb"]]
        }

        let model = try ApprovalCardFixtures.model(tampered)

        XCTAssertNotEqual(model.localDigest, "6NXjSPaS0aE4SuoZtZCJ0gQ6hCM6xiV_emjjUgPnRVE")
        XCTAssertFalse(model.digestMatches)
        XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs))
        XCTAssertTrue(model.isDenyOnly)
        XCTAssertEqual(model.denyOnlyText, "This request can't be checked here: Allow it on kobe")
    }

    func testSwappingAHiddenCharacterForItsTokenAsPlainTextMakesTheCardUnallowable() throws {
        let golden = try ApprovalCardFixtures.card("rlo")
        let swapped = ApprovalCardFixtures.editingLines(golden) { lines in
            lines[0]["segments"] = [["kind": "plain", "text": "echo a"],
                                    ["kind": "plain", "text": "\u{27E8}U+202E RLO\u{27E9}"],
                                    ["kind": "plain", "text": "b"]]
        }

        let model = try ApprovalCardFixtures.model(swapped)

        XCTAssertNotEqual(model.localDigest, "9xZPv2CNtNI1iQjr-U9_CZYhDkLN-vAwcYwFQEnuDu0")
        XCTAssertFalse(model.digestMatches)
        XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs))
    }

    func testANonAsciiLookAlikeShownAsPlainTextIsNotCheckableEvenWhenTheDigestAgrees() throws {
        let golden = try ApprovalCardFixtures.card("non-ascii")
        // The same characters, but arriving unmarked inside one plain run.
        let unmarked = ApprovalCardFixtures.editingLines(golden) {
            $0[0]["segments"] = [["kind": "plain", "text": "echo h\u{E9}llo w\u{F6}rld \u{1F642}"]]
        }
        let card = try ApprovalCardFixtures.consistent(unmarked)

        let model = try ApprovalCardFixtures.model(card)

        XCTAssertTrue(model.digestMatches)
        XCTAssertFalse(model.roundTripOK)
        XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs))
    }

    func testACardWhoseClaimedDigestIsWrongCanBeDeniedButNeverAllowed() throws {
        var card = try ApprovalCardFixtures.card("plain-bash")
        card["card_digest"] = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"

        let model = try ApprovalCardFixtures.model(card)

        XCTAssertFalse(model.digestMatches)
        XCTAssertEqual(model.localDigest, "6NXjSPaS0aE4SuoZtZCJ0gQ6hCM6xiV_emjjUgPnRVE",
                       "what the phone signs is what it drew, not what the frame claims")
        XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs))
        XCTAssertTrue(model.isDenyOnly)
    }

    // MARK: - When Allow is offered

    func testAllowIsOfferedForThePlainGolden() throws {
        let model = try ApprovalCardFixtures.model(named: "plain-bash")

        XCTAssertTrue(model.allowAvailable(atMs: insideLifetimeMs))
        XCTAssertFalse(model.isDenyOnly)
        XCTAssertNil(model.denyOnlyText)
    }

    func testAllowIsNotOfferedWhenTheHostSaysDenyOnlyAndTheWordsSayWhy() throws {
        let reasons: [(String, ApprovalDenyOnly, String)] = [
            ("remote_command", .remoteCommand, "Remote and production commands stay on kobe"),
            ("unchecked_command", .uncheckedCommand, "Too complex to check here: Allow it on kobe"),
            ("stays_on_host", .staysOnHost, "This kind of request stays on kobe"),
            ("settings_write", .settingsWrite, "Changes to Claude's or Nostromo's own settings stay on kobe"),
            ("hidden_characters", .hiddenCharacters, "Contains hidden characters: Allow it on kobe"),
            ("too_long", .tooLong, "Too long to check here: Allow it on kobe"),
            ("secret", .secret, "Contains something that looks like a secret: Allow it on kobe"),
            ("protected_target", .protectedTarget(nil), "Touches a protected location: Allow it on kobe"),
            ("a_reason_from_a_newer_daemon", .unknown, "This kind of request stays on kobe"),
        ]

        for (wire, expected, words) in reasons {
            var card = try ApprovalCardFixtures.card("plain-bash")
            card["deny_only"] = wire
            let model = try ApprovalCardFixtures.model(card)

            XCTAssertEqual(model.card.denyOnly, expected, wire)
            XCTAssertTrue(model.digestMatches, "\(wire): the card is whole, the host's word alone keeps Allow off")
            XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs), wire)
            XCTAssertTrue(model.isDenyOnly, wire)
            XCTAssertEqual(model.denyOnlyText, words, wire)
        }
    }

    // MARK: - A protected location

    /// Every name the daemon can send, the case it decodes to, and the words shown for it.
    private let protectedNames: [(wire: String, name: ApprovalProtectedName, shown: String)] = [
        ("claude_json", .claudeJson, ".claude.json"),
        ("claude_folder", .claudeFolder, ".claude"),
        ("nostromo_folder", .nostromoFolder, ".nostromo"),
        ("claude_local_md", .claudeLocalMd, "CLAUDE.local.md"),
        ("claude_md", .claudeMd, "CLAUDE.md"),
        ("agents_md", .agentsMd, "AGENTS.md"),
        ("mcp_json", .mcpJson, ".mcp.json"),
        ("nostromo_config", .nostromoConfig, "Nostromo's config.toml"),
    ]

    func testTheProtectedTargetGoldenSaysItTouchesTheClaudeFolderAndCannotBeAllowed() throws {
        let model = try ApprovalCardFixtures.model(named: "protected-target")

        XCTAssertEqual(model.card.denyOnly, ApprovalDenyOnly.protectedTarget(.claudeFolder))
        XCTAssertEqual(model.denyOnlyText, "Touches a protected location (.claude): Allow it on kobe")
        XCTAssertTrue(model.digestMatches)
        XCTAssertTrue(model.isDenyOnly)
        XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs))
    }

    func testEveryProtectedNameIsShownInItsOwnWordsAndNeverOffersAllow() throws {
        for (wire, name, shown) in protectedNames {
            var card = try ApprovalCardFixtures.card("plain-bash")
            card["deny_only"] = "protected_target"
            card["protected_name"] = wire
            let model = try ApprovalCardFixtures.model(card)

            XCTAssertEqual(model.card.denyOnly, ApprovalDenyOnly.protectedTarget(name), wire)
            XCTAssertEqual(model.denyOnlyText, "Touches a protected location (\(shown)): Allow it on kobe", wire)
            XCTAssertTrue(model.digestMatches, "\(wire): the card is whole, the host's word alone keeps Allow off")
            XCTAssertTrue(model.isDenyOnly, wire)
            XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs), wire)
        }
    }

    func testARefusedAnswerOnAProtectedTargetCardGivesTheSameWords() {
        for (wire, name, shown) in protectedNames {
            XCTAssertEqual(ActCopy.approvalRefusal(.denyOnly, host: "kobe", device: "iPhone",
                                                   denyOnly: .protectedTarget(name)),
                           "Touches a protected location (\(shown)): Allow it on kobe", wire)
        }
        XCTAssertEqual(ActCopy.approvalRefusal(.denyOnly, host: "kobe", device: "iPhone",
                                               denyOnly: .protectedTarget(nil)),
                       "Touches a protected location: Allow it on kobe")
    }

    func testTheProtectedNameIsNotPartOfTheDigest() throws {
        var card = try ApprovalCardFixtures.card("plain-bash")
        card["deny_only"] = "protected_target"
        let without = try ApprovalCardFixtures.model(card).localDigest

        card["protected_name"] = "claude_md"

        XCTAssertEqual(try ApprovalCardFixtures.model(card).localDigest, without)
    }

    func testAllowIsNotOfferedUnlessTheFocusApprovalsGateIsOpen() throws {
        for gate: ApprovalsGate in [.switchedOff, .notAccepted, .focusClosed, .unknown] {
            let model = try ApprovalCardFixtures.model(named: "plain-bash", gate: gate)
            XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs), "\(gate)")
        }
        XCTAssertTrue(try ApprovalCardFixtures.model(named: "plain-bash", gate: .open).allowAvailable(atMs: insideLifetimeMs))
    }

    func testAllowIsNotOfferedOnceTheCardIsPastItsDeadline() throws {
        let model = try ApprovalCardFixtures.model(named: "plain-bash")
        let deadline = model.card.deadlineAtMs

        XCTAssertTrue(model.allowAvailable(atMs: deadline - 1))
        XCTAssertFalse(model.allowAvailable(atMs: deadline))
        XCTAssertFalse(model.allowAvailable(atMs: deadline + 60_000))
        XCTAssertFalse(model.isExpired(atMs: deadline - 1))
        XCTAssertTrue(model.isExpired(atMs: deadline))
    }

    func testAllowIsNotOfferedWhenTheTextWasOmittedEvenIfTheHostDidNotSayDenyOnly() throws {
        var card = try ApprovalCardFixtures.card("text-omitted")
        card["deny_only"] = NSNull()
        let model = try ApprovalCardFixtures.model(try ApprovalCardFixtures.consistent(card))

        XCTAssertNil(model.card.denyOnly)
        XCTAssertTrue(model.digestMatches)
        XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs))
        XCTAssertEqual(model.denyOnlyText, "Too long to check here: Allow it on kobe")
    }

    func testAllowIsNotOfferedWhenThePhoneFindsAHiddenCharacterTheHostDidNotFlag() throws {
        var card = try ApprovalCardFixtures.card("rlo")
        card["deny_only"] = NSNull()
        let model = try ApprovalCardFixtures.model(try ApprovalCardFixtures.consistent(card))

        XCTAssertNil(model.card.denyOnly)
        XCTAssertEqual(model.invisibleRunCount, 1)
        XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs))
        XCTAssertTrue(model.isDenyOnly)
        XCTAssertEqual(model.denyOnlyText, "This request can't be checked here: Allow it on kobe")
    }

    func testAllowIsNotOfferedWhenTheTextFailsItsOwnCheck() throws {
        let golden = try ApprovalCardFixtures.card("plain-bash")
        let broken: [(String, [String: Any])] = [
            ("a plain run that hides a character",
             ApprovalCardFixtures.editingLines(golden) { $0[0]["segments"] = [["kind": "plain", "text": "ls\u{200B}-la"]] }),
            ("line numbers out of order",
             ApprovalCardFixtures.editingLines(golden) { $0[0]["number"] = 2 }),
            ("a line of a kind this build does not know",
             ApprovalCardFixtures.editingLines(golden) { $0[0]["kind"] = "teleport" }),
        ]

        for (what, edited) in broken {
            let model = try ApprovalCardFixtures.model(try ApprovalCardFixtures.consistent(edited))

            XCTAssertTrue(model.digestMatches, "\(what): the digest agrees, so only the text check can keep Allow off")
            XCTAssertFalse(model.roundTripOK, what)
            XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs), what)
            XCTAssertTrue(model.isDenyOnly, what)
            XCTAssertEqual(model.denyOnlyText, "This request can't be checked here: Allow it on kobe", what)
        }
    }

    func testAllowIsEnabledOnlyOnceTheEndOfTheTextHasBeenOnScreenForASecond() throws {
        let model = try ApprovalCardFixtures.model(named: "plain-bash")
        let t0 = ContinuousClock.now
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: model.localDigest, at: t0)

        XCTAssertTrue(model.allowAvailable(atMs: insideLifetimeMs))
        XCTAssertFalse(model.allowEnabled(atMs: insideLifetimeMs, gate: gate, at: t0 + .seconds(5)), "end never seen")

        gate.endBecameVisible(digest: model.localDigest, at: t0 + .seconds(5))

        XCTAssertFalse(model.allowEnabled(atMs: insideLifetimeMs, gate: gate, at: t0 + .milliseconds(5500)), "seen, not for a second yet")
        XCTAssertTrue(model.allowEnabled(atMs: insideLifetimeMs, gate: gate, at: t0 + .milliseconds(6100)))
        XCTAssertFalse(model.allowEnabled(atMs: model.card.deadlineAtMs, gate: gate, at: t0 + .milliseconds(6100)),
                       "read, but past its deadline")
    }

    // MARK: - Words

    func testTheHeaderAndTheAgentsClaimAreInThePhonesWords() throws {
        let model = try ApprovalCardFixtures.model(named: "plain-bash")

        XCTAssertEqual(model.header, "Cody on kobe wants to run Bash")
        XCTAssertEqual(model.agentClaim, "Cody says: List the files")
        XCTAssertEqual(model.workingDirectory, "/Users/rivera/Code/blog")
    }
}

// MARK: - Through the chat store

@MainActor
final class ApprovalCardStoreTests: XCTestCase {

    private struct Rig {
        let store: HostedChatStore
        let transport: ChatFakeTransport
    }

    private func makeRig(wantsCards: @escaping () -> Bool = { true }, host: String = "kobe") -> Rig {
        let transport = ChatFakeTransport()
        let scheduler = ChatTestScheduler()
        let store = HostedChatStore(host: host, tag: "cody-1", client: transport, cache: nil,
                                    connected: true, hostPresent: true,
                                    now: { Date(timeIntervalSince1970: 1_800_000_000) },
                                    schedule: { delay, action in scheduler.schedule(delay, action) },
                                    wantsApprovalCards: wantsCards, layoutExecutor: .inline)
        store.open()
        return Rig(store: store, transport: transport)
    }

    private func deliver(_ data: Data, _ rig: Rig) async {
        rig.transport.frames.send(ServerMsg.decodeHosted(from: data))
        await actPump()
    }

    private func deliverCard(_ rig: Rig, id: String, stall: String? = nil, createdAtMs: UInt64 = 1_733_400_000_000,
                             digest: String = "digest-1", host: String = "kobe") async throws {
        var card = try ApprovalCardFixtures.card("plain-bash")
        card["card_id"] = id
        card["stall_id"] = stall ?? "stall-\(id)"
        card["created_at_ms"] = createdAtMs
        card["card_digest"] = digest
        await deliver(try ApprovalCardFixtures.frameData(card, host: host), rig)
    }

    private func deliverStall(_ rig: Rig, id: String, state: String) async throws {
        let frame: [String: Any] = ["type": "session_approval_stall", "tag": "cody-1", "host": "kobe",
                                    "stall_id": id, "tool": "Bash", "target": "ls", "state": state]
        await deliver(try JSONSerialization.data(withJSONObject: frame), rig)
    }

    private func deliverGate(_ rig: Rig, approvals: String?) async throws {
        var frame: [String: Any] = ["type": "session_device_gate", "tag": "cody-1", "host": "kobe", "open": true]
        if let approvals { frame["approvals"] = approvals }
        await deliver(try JSONSerialization.data(withJSONObject: frame), rig)
    }

    // MARK: Cards

    func testTwoCardsAreShownOldestFirstWhateverOrderTheyArrived() async throws {
        let rig = makeRig()

        try await deliverCard(rig, id: "newer", createdAtMs: 1_733_400_050_000)
        try await deliverCard(rig, id: "older", createdAtMs: 1_733_400_010_000)

        XCTAssertEqual(rig.store.approvalCards.map(\.cardId), ["older", "newer"])
        XCTAssertEqual(rig.store.currentApprovalCard?.cardId, "older")
    }

    func testAnApprovedOrDeniedStallTakesItsCardAway() async throws {
        let rig = makeRig()
        try await deliverCard(rig, id: "a", stall: "stall-a", createdAtMs: 1_733_400_010_000)
        try await deliverCard(rig, id: "b", stall: "stall-b", createdAtMs: 1_733_400_020_000)
        try await deliverCard(rig, id: "c", stall: "stall-c", createdAtMs: 1_733_400_030_000)

        try await deliverStall(rig, id: "stall-a", state: "approved")
        XCTAssertEqual(rig.store.approvalCards.map(\.cardId), ["b", "c"])

        try await deliverStall(rig, id: "stall-b", state: "denied")
        XCTAssertEqual(rig.store.approvalCards.map(\.cardId), ["c"])
        XCTAssertEqual(rig.store.currentApprovalCard?.cardId, "c")
    }

    func testAStallStillWaitingKeepsItsCard() async throws {
        let rig = makeRig()
        try await deliverCard(rig, id: "a", stall: "stall-a")

        try await deliverStall(rig, id: "stall-a", state: "waiting")

        XCTAssertEqual(rig.store.approvalCards.map(\.cardId), ["a"])
    }

    func testAResentCardWithANewDigestReplacesTheOldOne() async throws {
        let rig = makeRig()
        try await deliverCard(rig, id: "a", digest: "digest-1")

        try await deliverCard(rig, id: "a", digest: "digest-2")

        XCTAssertEqual(rig.store.approvalCards.count, 1)
        XCTAssertEqual(rig.store.currentApprovalCard?.cardDigest, "digest-2")
    }

    func testACardForAnotherHostOrFocusIsIgnored() async throws {
        let rig = makeRig()

        try await deliverCard(rig, id: "elsewhere", host: "studio")

        XCTAssertTrue(rig.store.approvalCards.isEmpty)
        XCTAssertNil(rig.store.currentApprovalCard)
    }

    // MARK: Attach

    func testTheAttachAsksForCardsWhenTheDeviceHoldsAct() {
        let rig = makeRig(wantsCards: { true })

        let attaches = rig.transport.sends("session_attach")

        XCTAssertEqual(attaches.count, 1)
        XCTAssertEqual(attaches.first?["approval_cards"] as? Bool, true)
        XCTAssertEqual(attaches.first?["host"] as? String, "kobe")
    }

    func testTheAttachOmitsTheKeyWhenTheDeviceDoesNotHoldAct() throws {
        let rig = makeRig(wantsCards: { false })

        let attach = try XCTUnwrap(rig.transport.sends("session_attach").first)

        XCTAssertFalse(attach.keys.contains("approval_cards"), "a View-tier device does not even name the key")
    }

    // MARK: Gate

    func testTheApprovalsGateIsStoredAsTheHostSaysIt() async throws {
        let rig = makeRig()
        XCTAssertEqual(rig.store.approvalsGate, .unknown, "before the host says anything")

        let wires: [(String, ApprovalsGate)] = [("open", .open), ("switched_off", .switchedOff),
                                                ("not_accepted", .notAccepted), ("focus_closed", .focusClosed)]
        for (wire, expected) in wires {
            try await deliverGate(rig, approvals: wire)
            XCTAssertEqual(rig.store.approvalsGate, expected, wire)
        }
    }

    func testAnOlderDaemonLeavesTheGateUnknownAndSendsNoCards() async throws {
        let rig = makeRig()

        try await deliverGate(rig, approvals: nil)

        XCTAssertEqual(rig.store.approvalsGate, .unknown)
        XCTAssertTrue(rig.store.approvalCards.isEmpty)
        XCTAssertNil(rig.store.currentApprovalCard)
    }
}
