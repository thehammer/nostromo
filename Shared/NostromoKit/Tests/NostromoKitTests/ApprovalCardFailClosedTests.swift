// NostromoKit — ApprovalCardFailClosedTests.swift
//
// A card frame this build cannot fully understand must never be allowable. What these guard:
//   * `deny_only` MISSING from the frame (the daemon always sends it: null when Allow is possible)
//     is Deny-only, in the words of "can't be checked here"; an explicit null is allowable;
//   * a `tool_kind` or `reason_kind` this build does not know is Deny-only the same way; the known
//     ones are untouched;
//   * an explicit `deny_only` string wins over all of it, and one this build does not know stays
//     `unknown` (Deny only, with the neutral words);
//   * every golden the daemon wrote carries the `deny_only` key, so the daemon's frames never trip
//     the missing-key rule;
//   * a `protected_name` this build cannot read (unknown, the wrong type, absent) costs the name, never
//     the card: it is still a protected-target card, Deny only, in the words without a name.

import XCTest
@testable import NostromoKit

final class ApprovalCardFailClosedTests: XCTestCase {

    private let insideLifetimeMs: UInt64 = 1_733_400_001_000

    private func goldenCard() throws -> [String: Any] { try ApprovalCardFixtures.card("plain-bash") }

    // MARK: - deny_only

    func testACardWhoseDenyOnlyKeyIsMissingIsDenyOnlyWithTheCantCheckWords() throws {
        var card = try goldenCard()
        card.removeValue(forKey: "deny_only")

        let model = try ApprovalCardFixtures.model(card)

        XCTAssertEqual(model.card.denyOnly, .cantCheck)
        XCTAssertTrue(model.isDenyOnly)
        XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs))
        XCTAssertEqual(model.denyOnlyText, ActCopy.cantCheckHere(host: "kobe"))
        XCTAssertEqual(model.denyOnlyText, "This request can't be checked here: Allow it on kobe")
        XCTAssertTrue(model.digestMatches, "the card is whole: the missing key alone keeps Allow off")
    }

    func testAnExplicitNullDenyOnlyIsAllowable() throws {
        var card = try goldenCard()
        card["deny_only"] = NSNull()

        let model = try ApprovalCardFixtures.model(card)

        XCTAssertNil(model.card.denyOnly)
        XCTAssertFalse(model.isDenyOnly)
        XCTAssertTrue(model.allowAvailable(atMs: insideLifetimeMs))
        XCTAssertNil(model.denyOnlyText)
    }

    func testAnExplicitDenyOnlyStringWinsAndAnUnknownOneStaysUnknown() throws {
        var card = try goldenCard()
        card["deny_only"] = "a_reason_from_a_newer_daemon"
        XCTAssertEqual(try ApprovalCardFixtures.wire(card).denyOnly, .unknown)

        card["deny_only"] = "secret"
        card["tool_kind"] = "teleport"
        XCTAssertEqual(try ApprovalCardFixtures.wire(card).denyOnly, .secret, "the host's own reason is kept")

        card["deny_only"] = "a_reason_from_a_newer_daemon"
        XCTAssertEqual(try ApprovalCardFixtures.wire(card).denyOnly, .unknown, "an unknown reason is not turned into can't-check")
        XCTAssertEqual(try ApprovalCardFixtures.model(card).denyOnlyText, "This kind of request stays on kobe")
    }

    func testEveryGoldenTheDaemonWroteCarriesTheDenyOnlyKey() throws {
        let objects: [(String, [String: Any])] = [
            ("approval-card-digest-bash-extras.json", try ApprovalCardFixtures.object("approval-card-digest-bash-extras.json")),
            ("approval-card-digest-edit.json", try ApprovalCardFixtures.object("approval-card-digest-edit.json")),
            ("approval-card-digest-heredoc.json", try ApprovalCardFixtures.object("approval-card-digest-heredoc.json")),
            ("approval-card-digest-non-ascii.json", try ApprovalCardFixtures.object("approval-card-digest-non-ascii.json")),
            ("approval-card-digest-plain-bash.json", try ApprovalCardFixtures.object("approval-card-digest-plain-bash.json")),
            ("approval-card-digest-protected-target.json", try ApprovalCardFixtures.object("approval-card-digest-protected-target.json")),
            ("approval-card-digest-rlo.json", try ApprovalCardFixtures.object("approval-card-digest-rlo.json")),
            ("approval-card-digest-text-omitted.json", try ApprovalCardFixtures.object("approval-card-digest-text-omitted.json")),
            ("server-session-approval-card.json", try ApprovalCardFixtures.object("server-session-approval-card.json")),
        ]
        XCTAssertEqual(objects.count, 9)

        for (file, object) in objects {
            let card = try XCTUnwrap(object["card"] as? [String: Any], file)
            XCTAssertTrue(card.keys.contains("deny_only"), "\(file) has no deny_only key: the daemon always sends it")
            // And each decodes without tripping the fail-closed rule for a missing key.
            XCTAssertNotEqual(try ApprovalCardFixtures.wire(card).denyOnly, .cantCheck, file)
        }
    }

    // MARK: - protected_name

    func testAProtectedNameThatIsAbsentUnknownOrMalformedCostsOnlyTheName() throws {
        let values: [(String, Any?)] = [
            ("absent", nil),
            ("null", NSNull()),
            ("unknown", "a_name_from_a_newer_daemon"),
            ("empty", ""),
            ("request text", "/Users/rivera/.claude/settings.json"),
            ("a number", 5),
            ("a boolean", true),
            ("an object", ["name": "claude_md"]),
            ("an array", ["claude_md"]),
        ]

        for (what, value) in values {
            var card = try goldenCard()
            card["deny_only"] = "protected_target"
            card["protected_name"] = value

            let model = try ApprovalCardFixtures.model(card)

            guard case .protectedTarget(_)? = model.card.denyOnly else {
                XCTFail("\(what): not a protected-target card, but \(String(describing: model.card.denyOnly))")
                continue
            }
            XCTAssertEqual(model.denyOnlyText, "Touches a protected location: Allow it on kobe", what)
            XCTAssertTrue(model.isDenyOnly, what)
            XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs), what)
        }
    }

    func testAProtectedNameBesideAnotherReasonChangesNothing() throws {
        var card = try goldenCard()
        card["deny_only"] = "settings_write"
        card["protected_name"] = "claude_md"

        let model = try ApprovalCardFixtures.model(card)

        XCTAssertEqual(model.card.denyOnly, .settingsWrite)
        XCTAssertEqual(model.denyOnlyText, "Changes to Claude's or Nostromo's own settings stay on kobe")
    }

    // MARK: - tool_kind and reason_kind

    func testAnUnknownToolKindIsDenyOnlyAsCantCheck() throws {
        var card = try goldenCard()
        card["tool_kind"] = "teleport"

        let model = try ApprovalCardFixtures.model(card)

        XCTAssertEqual(model.card.denyOnly, .cantCheck)
        XCTAssertTrue(model.isDenyOnly)
        XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs))
        XCTAssertEqual(model.denyOnlyText, ActCopy.cantCheckHere(host: "kobe"))
    }

    func testAnUnknownReasonKindIsDenyOnlyAsCantCheck() throws {
        var card = try goldenCard()
        card["reason_kind"] = "a_reason_kind_from_the_future"

        let model = try ApprovalCardFixtures.model(card)

        XCTAssertEqual(model.card.denyOnly, .cantCheck)
        XCTAssertTrue(model.isDenyOnly)
        XCTAssertEqual(model.denyOnlyText, ActCopy.cantCheckHere(host: "kobe"))
    }

    func testEveryKnownToolKindAndReasonKindIsLeftAlone() throws {
        for kind in ["bash", "edit", "write", "notebook_edit", "mcp", "other"] {
            var card = try goldenCard()
            card["tool_kind"] = kind
            XCTAssertNil(try ApprovalCardFixtures.wire(card).denyOnly, "tool_kind \(kind)")
        }
        for reason in ["ask_rule", "safety_check", "settings_write", "other"] {
            var card = try goldenCard()
            card["reason_kind"] = reason
            XCTAssertNil(try ApprovalCardFixtures.wire(card).denyOnly, "reason_kind \(reason)")
        }
    }
}
