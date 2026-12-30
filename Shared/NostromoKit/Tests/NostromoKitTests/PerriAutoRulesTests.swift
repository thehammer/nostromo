// NostromoKit — PerriAutoRulesTests.swift
//
// The rules a person reads before turning auto mode on. What these guard: the exact words of version 1, that a
// version this build does not know has no words at all (so it cannot be agreed to), that the words promise no
// limit or repository list that does not exist, and that the digest signed is that of these rules.

import XCTest
@testable import NostromoKit

final class PerriAutoRulesTests: XCTestCase {

    private func version1() throws -> PerriAutoRules {
        try XCTUnwrap(PerriAutoRules.rules(for: 1))
    }

    func testTheRulesOfVersionOne() throws {
        let rules = try version1()

        XCTAssertEqual(rules.version, 1)
        XCTAssertEqual(rules.lines(postsAs: "your GitHub account on mac-b"), [
            "Posts as your GitHub account on mac-b on any repository it can review.",
            "Only when Perri is confident, her checks were complete and nothing she ran was refused.",
            "Never: your own PRs · approvals while checks are not green · PRs that changed since she read them · text with a link, @mention, image or HTML · PRs from people who are not members or collaborators (dependabot is allowed) · a draft that may contain a secret · anything you left for this Mac.",
            "No limit of its own: GitHub's limits apply. If GitHub refuses or slows a review, or a result is unknown, or three reviews in a row fail, auto mode turns itself off.",
            "An approval can count as a required review and let a teammate merge. GitHub reviews cannot be undone; you can answer a wrong one with a new review.",
            "Turns off by itself after 7 days unless you keep it on.",
        ])
    }

    func testAVersionThisBuildDoesNotKnowHasNoRules() {
        for version in [0, 2, 99] {
            XCTAssertNil(PerriAutoRules.rules(for: version), "version \(version)")
        }
    }

    func testNoRuleSpeaksOfAnHourlyCountOrARepositoryList() throws {
        let lines = try version1().lines(postsAs: PerriAutoRules.phoneAccount(host: "mac-b"))

        for line in lines {
            for phrase in ["this hour", "per hour", "an hour", "hourly", "/hour", "of 20", "repositories:",
                           "these repositories", "listed repositor"] {
                XCTAssertFalse(line.lowercased().contains(phrase), "\(phrase) in: \(line)")
            }
        }
    }

    func testTheRulesDigestIsThatOfTheirVersion() throws {
        XCTAssertEqual(try version1().scopeDigest, PerriAutoFixtures.digestV1)
    }

    func testThePhonesNameForTheAccountNamesTheMacNotALogin() {
        XCTAssertEqual(PerriAutoRules.phoneAccount(host: "mac-b"), "your GitHub account on mac-b")
        XCTAssertEqual(PerriAutoRules.updateNostromo, "Update Nostromo to turn auto mode on here")
    }
}
