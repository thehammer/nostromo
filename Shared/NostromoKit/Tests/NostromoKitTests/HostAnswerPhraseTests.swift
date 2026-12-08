// NostromoKit — HostAnswerPhraseTests.swift
//
// "Answer it on <the Mac that holds it>", never a guess. What these guard:
//   * `ReasonPhrases.answerOn(host:)` names a host the phone KNOWS (the row's own host), drawn forced
//     left to right (`ApprovalBidi`); no host, an empty one or one longer than 64 characters says
//     "Answer it on your Mac" (an old cached item, a push naming no host);
//   * whatever a name holds (Hebrew, Arabic, emoji, spaces, control or bidi-override characters) it is
//     still named, as plain text, inside one left-to-right override and its pop;
//   * in the merged queue a personal satellite's decision row and its approval row (when this phone
//     cannot answer it) name that satellite; a work host's rows (metadata only) and the primary's own
//     rows keep "Answer it on your Mac"; a row this phone CAN answer keeps "Answer it here";
//   * the old unwrapped helpers (`HostedChatCopy.answerOnHost`, `ActCopy.answerOnHost`) are gone, so a
//     host name cannot reach a sentence without passing through `answerOn(host:)`.

import XCTest
@testable import NostromoKit

final class HostAnswerPhraseTests: XCTestCase {

    private func named(_ name: String) -> String { "Answer it on " + ApprovalBidi.forced(name) }

    // MARK: - The phrase

    func testAKnownHostIsNamedAndForcedLeftToRight() {
        XCTAssertEqual(ReasonPhrases.answerOn(host: "kobe"), "Answer it on \u{202D}kobe\u{202C}")
        XCTAssertEqual(ReasonPhrases.answerOn(host: "kobe"), "Answer it on " + ApprovalBidi.forced("kobe"))
    }

    func testNoHostSaysYourMac() {
        XCTAssertEqual(ReasonPhrases.answerOn(host: nil), ReasonPhrases.answerOnYourMac)
        XCTAssertEqual(ReasonPhrases.answerOnYourMac, "Answer it on your Mac")
    }

    func testAnEmptyHostSaysYourMac() {
        XCTAssertEqual(ReasonPhrases.answerOn(host: ""), ReasonPhrases.answerOnYourMac)
    }

    func testTheLongestNameIsSixtyFourCharacters() {
        XCTAssertEqual(ReasonPhrases.maxHostNameLength, 64)
    }

    func testASixtyFourCharacterNameIsNamedAndASixtyFiveCharacterOneIsNot() {
        let longest = String(repeating: "k", count: 64)
        let tooLong = String(repeating: "k", count: 65)

        XCTAssertEqual(ReasonPhrases.answerOn(host: longest), named(longest))
        XCTAssertEqual(ReasonPhrases.answerOn(host: tooLong), ReasonPhrases.answerOnYourMac)
        XCTAssertFalse(ReasonPhrases.answerOn(host: tooLong).contains("kkkk"), "a too long name is not drawn at all")
    }

    func testTheLimitCountsCharactersNotBytes() {
        // 64 two-byte letters are 128 bytes but 64 characters; 65 are too many.
        let fits = String(repeating: "é", count: 64)
        let tooMany = String(repeating: "é", count: 65)

        XCTAssertEqual(ReasonPhrases.answerOn(host: fits), named(fits))
        XCTAssertEqual(ReasonPhrases.answerOn(host: tooMany), ReasonPhrases.answerOnYourMac)
    }

    // MARK: - Unusual names

    func testNamesInOtherScriptsAreStillNamedInsideOneOverride() {
        for name in ["שלום", "مرحبا", "mv א 1 2 ב", "🖥️ studio", "Köbe-Mac", "東京"] {
            let phrase = ReasonPhrases.answerOn(host: name)

            XCTAssertEqual(phrase, named(name), name)
            XCTAssertEqual(phrase.components(separatedBy: ApprovalBidi.lro).count - 1, 1, "one override for \(name)")
            XCTAssertEqual(phrase.components(separatedBy: ApprovalBidi.pdf).count - 1, 1, "one pop for \(name)")
            XCTAssertTrue(phrase.hasPrefix("Answer it on " + ApprovalBidi.lro), name)
            XCTAssertTrue(phrase.hasSuffix(ApprovalBidi.pdf), "the override ends the sentence for \(name)")
        }
    }

    func testSpacesInANameAreKept() {
        let name = "  my  mac "

        XCTAssertEqual(ReasonPhrases.answerOn(host: name), named(name))
    }

    func testAWhitespaceOnlyNameIsStillANameNotAGuess() {
        XCTAssertEqual(ReasonPhrases.answerOn(host: " "), named(" "))
    }

    func testControlAndBidiCharactersAreDroppedSoANameCannotCloseTheOverride() {
        let cases: [(String, String)] = [("bell\u{07}mac", "bellmac"), ("tab\tmac", "tabmac"), ("\u{202E}evil", "evil"),
                                         ("evil\u{202E}", "evil"), ("a\u{2066}b\u{2069}c", "abc"),
                                         ("zero\u{200B}width", "zerowidth"), ("\u{202C}\u{202E}x", "x")]
        for (name, shown) in cases {
            let phrase = ReasonPhrases.answerOn(host: name)

            XCTAssertEqual(phrase, named(shown), "\(name.unicodeScalars.map(\.value))")
            XCTAssertEqual(phrase.components(separatedBy: ApprovalBidi.lro).count - 1, 1)
            XCTAssertEqual(phrase.components(separatedBy: ApprovalBidi.pdf).count - 1, 1)
        }
    }

    func testANameOfNothingButControlCharactersIsNotKnown() {
        XCTAssertEqual(ReasonPhrases.answerOn(host: "\u{202E}\u{200B}"), ReasonPhrases.answerOnYourMac)
    }

    func testANameWithoutOverrideCharactersGetsExactlyOneOverrideAndOnePop() {
        let phrase = ReasonPhrases.answerOn(host: "studio")

        XCTAssertEqual(phrase.unicodeScalars.filter { $0 == "\u{202D}" }.count, 1)
        XCTAssertEqual(phrase.unicodeScalars.filter { $0 == "\u{202C}" }.count, 1)
    }

    // MARK: - The merged queue

    private func rows(egress: [String: HostEgress], decisions: [String: [HostedDecision]] = [:],
                      approvals: [String: [String: Int]] = [:], answerHere: Set<String> = []) -> [MergedQueueRow] {
        MergedQueue.rows(primaryJobs: [], primarySessions: [], hostedJobs: [:], hostedSessions: [:],
                         egress: egress, primaryName: "Sendai", hostedDecisions: decisions,
                         approvalCounts: approvals, answerHereFocuses: answerHere)
    }

    private func decisionRow(host: String, egress: HostEgress?) throws -> MergedQueueRow {
        let decision = HostedDecision(host: host, tag: "cody-1", requestId: "d1", prompt: "Pick one?")
        let found = rows(egress: egress.map { [host: $0] } ?? [:], decisions: [host: [decision]])
        return try XCTUnwrap(found.first { $0.kind == .decision })
    }

    private func approvalRow(host: String, egress: HostEgress?, answerHere: Bool = false) throws -> MergedQueueRow {
        let found = rows(egress: egress.map { [host: $0] } ?? [:], approvals: [host: ["cody-1": 1]],
                         answerHere: answerHere ? ["\(host)|cody-1"] : [])
        return try XCTUnwrap(found.first { $0.kind == .approval })
    }

    func testAPersonalSatellitesDecisionRowNamesItsHost() throws {
        let row = try decisionRow(host: "kobe", egress: .personal)

        XCTAssertEqual(row.footnote, ReasonPhrases.answerOn(host: "kobe"))
        XCTAssertEqual(row.footnote, "Answer it on \u{202D}kobe\u{202C}")
    }

    func testAPersonalSatellitesApprovalRowThisPhoneCannotAnswerNamesItsHost() throws {
        let row = try approvalRow(host: "kobe", egress: .personal, answerHere: false)

        XCTAssertEqual(row.footnote, ReasonPhrases.answerOn(host: "kobe"))
    }

    func testEachPersonalSatelliteNamesItsOwnHost() throws {
        let found = rows(egress: ["kobe": .personal, "studio": .personal],
                         decisions: ["kobe": [HostedDecision(host: "kobe", tag: "cody-1", requestId: "d1", prompt: "")]],
                         approvals: ["studio": ["cody-1": 2]])

        XCTAssertEqual(try XCTUnwrap(found.first { $0.host == "kobe" }).footnote, ReasonPhrases.answerOn(host: "kobe"))
        XCTAssertEqual(try XCTUnwrap(found.first { $0.host == "studio" }).footnote, ReasonPhrases.answerOn(host: "studio"))
    }

    func testAWorkHostsDecisionRowKeepsYourMac() throws {
        let row = try decisionRow(host: "kobe", egress: .work)

        XCTAssertEqual(row.footnote, ReasonPhrases.answerOnYourMac, "a work host's name is not put in a new sentence")
    }

    func testAWorkHostsApprovalRowKeepsYourMacWhetherOrNotAnswerHereWasAsked() throws {
        XCTAssertEqual(try approvalRow(host: "kobe", egress: .work).footnote, ReasonPhrases.answerOnYourMac)
        XCTAssertEqual(try approvalRow(host: "kobe", egress: .work, answerHere: true).footnote,
                       ReasonPhrases.answerOnYourMac)
    }

    func testAHostWithNoReportedEgressIsTreatedAsWorkAndKeepsYourMac() throws {
        XCTAssertEqual(try decisionRow(host: "kobe", egress: nil).footnote, ReasonPhrases.answerOnYourMac)
        XCTAssertEqual(try approvalRow(host: "kobe", egress: nil).footnote, ReasonPhrases.answerOnYourMac)
    }

    func testThePrimarysOwnApprovalRowKeepsYourMac() throws {
        let found = MergedQueue.rows(primaryJobs: [], primarySessions: [], hostedJobs: [:], hostedSessions: [:],
                                     egress: [:], primaryName: "Sendai", approvalCounts: ["": ["cody-1": 1]])
        let row = try XCTUnwrap(found.first { $0.kind == .approval })

        XCTAssertNil(row.host)
        XCTAssertEqual(row.footnote, ReasonPhrases.answerOnYourMac, "the primary is the Mac the phone is paired to; no name is guessed")
    }

    func testAnApprovalRowThisPhoneCanAnswerKeepsAnswerItHere() throws {
        let row = try approvalRow(host: "kobe", egress: .personal, answerHere: true)

        XCTAssertEqual(row.footnote, ActCopy.answerHere)
        XCTAssertEqual(row.footnote, "Answer it here")
    }

    func testAPersonalSatelliteWithAnOverlongNameFallsBackToYourMac() throws {
        let name = String(repeating: "m", count: 65)

        XCTAssertEqual(try decisionRow(host: name, egress: .personal).footnote, ReasonPhrases.answerOnYourMac)
        XCTAssertEqual(try approvalRow(host: name, egress: .personal).footnote, ReasonPhrases.answerOnYourMac)
    }

    func testAPersonalSatelliteWithAnUnusualNameIsStillNamed() throws {
        let name = "מחשב 🖥️"

        XCTAssertEqual(try decisionRow(host: name, egress: .personal).footnote, named(name))
        XCTAssertEqual(try approvalRow(host: name, egress: .personal).footnote, named(name))
    }

    // MARK: - The old helpers are gone

    private func source(_ relative: String) throws -> String {
        var url = URL(fileURLWithPath: "\(#filePath)")
        for _ in 0..<3 { url.deleteLastPathComponent() }
        url.appendPathComponent("Sources/NostromoKit/\(relative)")
        XCTAssertTrue(FileManager.default.fileExists(atPath: url.path), "source not found at \(url.path)")
        return try String(contentsOf: url, encoding: .utf8)
    }

    func testNeitherCopyEnumDefinesAnAnswerOnHostSentenceAnyMore() throws {
        for file in ["Store/HostedChatCopy.swift", "Act/ActCopy.swift"] {
            let text = try source(file)

            XCTAssertFalse(text.contains("func answerOnHost"), "\(file) still builds \"Answer it on <host>\" without the override")
            XCTAssertFalse(text.contains("\"Answer it on \\("), "\(file) still interpolates a host into \"Answer it on\"")
        }
    }
}

// The primary has no Mac app of its own to name: an item whose host is the primary says "your Mac".
final class PrimaryHostAnswerPhraseTests: XCTestCase {

    func testTheHostThePhoneReachesTheprimaryAtIsNotNamed() {
        XCTAssertEqual(ReasonPhrases.answerOn(host: "tokyo", primaryAddress: "tokyo.local"), ReasonPhrases.answerOnYourMac)
        XCTAssertEqual(ReasonPhrases.answerOn(host: "Tokyo", primaryAddress: "tokyo"), ReasonPhrases.answerOnYourMac)
        XCTAssertEqual(ReasonPhrases.answerOn(host: "tokyo.local", primaryAddress: "tokyo.local"), ReasonPhrases.answerOnYourMac)
    }

    func testAnotherHostIsStillNamed() {
        XCTAssertEqual(ReasonPhrases.answerOn(host: "studio", primaryAddress: "tokyo.local"), ReasonPhrases.answerOn(host: "studio"))
    }

    func testAnIPAddressOnlyMatchesExactly() {
        XCTAssertEqual(ReasonPhrases.answerOn(host: "10", primaryAddress: "10.0.0.5"), ReasonPhrases.answerOn(host: "10"))
        XCTAssertEqual(ReasonPhrases.answerOn(host: "10.0.0.5", primaryAddress: "10.0.0.5"), ReasonPhrases.answerOnYourMac)
    }

    func testNoKnownPrimaryOrNoHostFallsBackToTheOrdinaryPhrase() {
        XCTAssertEqual(ReasonPhrases.answerOn(host: "tokyo", primaryAddress: nil), ReasonPhrases.answerOn(host: "tokyo"))
        XCTAssertEqual(ReasonPhrases.answerOn(host: nil, primaryAddress: "tokyo.local"), ReasonPhrases.answerOnYourMac)
    }
}
