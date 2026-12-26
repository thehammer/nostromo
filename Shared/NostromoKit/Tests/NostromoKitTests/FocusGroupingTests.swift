// NostromoKit — FocusGroupingTests.swift
//
// Behavioural tests for `buildFocusRows(_:prFor:)` (W8 —
// per-focus-pr-indicator). `FocusGrouping.swift` compiles directly into this
// test target, so these drive the real grouping/labelling logic — not a
// textual scan.
//
// `FocusMeta` has no hand-written initializer, only `Decodable` — so, same
// as `DaemonStoreTests.swift`'s `ActivityEvent`/`ActivityStreamWire`
// fixtures, this uses the compiler-synthesized memberwise init directly,
// which is reachable here because `@testable import` widens `internal`
// (the synthesized init's real access level on a `public` struct with no
// explicit `init`) to visible.

import XCTest
@testable import NostromoKit

final class FocusGroupingTests: XCTestCase {

    // MARK: - Fixture helper

    private func makeFocus(
        tag: String,
        agentName: String,
        projectName: String? = nil,
        org: String? = "Carefeed",
        isBuiltIn: Bool = false,
        sessionSummary: String? = nil
    ) -> FocusMeta {
        FocusMeta(
            tag: tag,
            displayName: agentName.capitalized,
            agentName: agentName,
            projectName: projectName,
            org: org,
            isBuiltIn: isBuiltIn,
            sessionSummary: sessionSummary
        )
    }

    private func focusRows(_ rows: [FocusRow]) -> [(meta: FocusMeta, secondary: String?)] {
        rows.compactMap { row in
            guard case let .focus(meta, _, secondary, _) = row else { return nil }
            return (meta, secondary)
        }
    }

    // MARK: - D6: every row's secondary is non-nil and non-empty with the default (no-PR) prFor

    func testEveryFocusRowGetsANonNilNonEmptySecondaryWithNoPRsAnywhere() {
        let builtIn = makeFocus(tag: "fred", agentName: "fred", isBuiltIn: true)
        let solo = makeFocus(tag: "cody-solo", agentName: "cody", projectName: "admin-portal")
        let groupA = makeFocus(tag: "cody-group", agentName: "cody", projectName: "nostromo")
        let groupB = makeFocus(tag: "redd-group", agentName: "redd", projectName: "nostromo")

        let rows = buildFocusRows([builtIn, solo, groupA, groupB])
        let focuses = focusRows(rows)

        XCTAssertFalse(focuses.isEmpty, "sanity check: the fixture must actually produce .focus rows")
        for (meta, secondary) in focuses {
            XCTAssertNotNil(secondary, "focus '\(meta.tag)' has a nil secondary — every row must render one (D6)")
            XCTAssertNotEqual(secondary, "", "focus '\(meta.tag)' has an empty-string secondary — this would still change row height")
        }
    }

    // MARK: - D5: a PR wins over an existing sessionSummary

    func testAFocusWithAPrShowsThePrLabelEvenWhenItAlsoHasASessionSummary() {
        let focus = makeFocus(
            tag: "cody-1", agentName: "cody", projectName: "admin-portal",
            sessionSummary: "Working on login flow"
        )
        let rows = buildFocusRows([focus]) { tag in
            tag == "cody-1" ? (repo: "Carefeed/admin-portal", number: 1234) : (nil, nil)
        }

        let focuses = focusRows(rows)
        XCTAssertEqual(focuses.count, 1)
        XCTAssertEqual(
            focuses[0].secondary,
            NostromoKit.FocusPRLabel.label(repo: "Carefeed/admin-portal", number: 1234),
            "a PR under review must win over an existing sessionSummary"
        )
        XCTAssertNotEqual(focuses[0].secondary, "Working on login flow")
    }

    // MARK: - Existing behavior preserved: no PR + sessionSummary shows the summary

    func testAFocusWithNoPrButASessionSummaryStillShowsTheSummary() {
        // sessionSummary is only ever consulted by buildFocusRows as a
        // fallback for INDENTED rows within a multi-focus repo group (a
        // solo-repo row hard-codes `secondary: nil` regardless of summary,
        // both before and after this wedge — see FocusGrouping.swift's
        // solo-count branch) — so this needs a second focus sharing the
        // same repo to land in that branch at all.
        let focus = makeFocus(
            tag: "cody-2", agentName: "cody", projectName: "admin-portal",
            sessionSummary: "Working on login flow"
        )
        let sibling = makeFocus(tag: "redd-2", agentName: "redd", projectName: "admin-portal")
        let rows = buildFocusRows([focus, sibling]) { _ in (nil, nil) }

        let focuses = Dictionary(uniqueKeysWithValues: focusRows(rows).map { ($0.meta.tag, $0.secondary) })
        XCTAssertEqual(focuses["cody-2"], "Working on login flow")
    }

    // MARK: - Perri: never the session summary

    // Guards: dropping the Perri special case (a stale summary standing in for the PR under review).
    func testAPerriFocusWithASummaryAndNoPrShowsNoPr() {
        let perri = makeFocus(tag: "perri-1", agentName: "perri", projectName: "admin-portal",
                              sessionSummary: "Reviewed something old")
        let sibling = makeFocus(tag: "redd-9", agentName: "redd", projectName: "admin-portal")
        let rows = buildFocusRows([perri, sibling]) { _ in (nil, nil) }
        let by = Dictionary(uniqueKeysWithValues: focusRows(rows).map { ($0.meta.tag, $0.secondary) })
        XCTAssertEqual(by["perri-1"], FocusPRLabel.noPR)
    }

    // Guards: the Perri rule leaking to the PR line (a Perri PR must still show).
    func testAPerriFocusWithAPrShowsThePrLine() {
        let perri = makeFocus(tag: "perri-2", agentName: "perri", projectName: "admin-portal",
                              sessionSummary: "Reviewed something old")
        let rows = buildFocusRows([perri]) { _ in (repo: "Carefeed/admin-portal", number: 7) }
        XCTAssertEqual(focusRows(rows)[0].secondary,
                       FocusPRLabel.label(repo: "Carefeed/admin-portal", number: 7))
    }

    // Guards: applying the Perri rule to every agent (non-Perri keeps its summary).
    func testANonPerriFocusWithASummaryAndNoPrStillShowsTheSummary() {
        let cody = makeFocus(tag: "cody-9", agentName: "cody", projectName: "admin-portal",
                             sessionSummary: "Working on login flow")
        let rows = buildFocusRows([cody]) { _ in (nil, nil) }
        XCTAssertEqual(focusRows(rows)[0].secondary, "Working on login flow")
    }

    // MARK: - Isolation: two focuses' PRs never bleed into each other or a third, PR-less focus

    func testTwoFocusesWithDifferentPrsProduceDifferentSecondariesAndLeaveAThirdUnaffected() {
        let focusA = makeFocus(tag: "focus-a", agentName: "cody", projectName: "admin-portal")
        let focusB = makeFocus(tag: "focus-b", agentName: "redd", projectName: "referral-monitor")
        let focusC = makeFocus(tag: "focus-c", agentName: "ada", projectName: "nostromo")

        let rows = buildFocusRows([focusA, focusB, focusC]) { tag in
            switch tag {
            case "focus-a": return (repo: "Carefeed/admin-portal", number: 100)
            case "focus-b": return (repo: "Carefeed/referral-monitor", number: 200)
            default: return (nil, nil)
            }
        }

        let focuses = Dictionary(uniqueKeysWithValues: focusRows(rows).map { ($0.meta.tag, $0.secondary) })

        XCTAssertEqual(focuses["focus-a"], "#100 · admin-portal")
        XCTAssertEqual(focuses["focus-b"], "#200 · referral-monitor")
        XCTAssertNotEqual(focuses["focus-a"], focuses["focus-b"], "two different focuses' PRs must never collapse to the same secondary")

        XCTAssertEqual(focuses["focus-c"], NostromoKit.FocusPRLabel.noPR, "a PR-less, summary-less focus must be unaffected by two other focuses each having their own PR")
    }

    // MARK: - Regression guard: FocusGrouping.swift must never read the machine-wide activeFocusAgentTag global

    func testFocusGroupingSourceNeverReferencesActiveFocusAgentTag() throws {
        let source = try Self.focusGroupingSource()
        XCTAssertFalse(source.contains("activeFocusAgentTag"), """
            FocusGrouping.swift must never read AppStore.activeFocusAgentTag — that property is a \
            single global clobbered by whichever window last switched focus, and the whole point \
            of the per-focus PR label is that it must render identically no matter which window \
            asks. `prFor` must be the only source of PR data this function ever consults.
            """)
    }

    // MARK: - Source helper

    private static func focusGroupingSource() throws -> String {
        let url = URL(fileURLWithPath: #filePath)      // …/Shared/NostromoKit/Tests/NostromoKitTests/FocusGroupingTests.swift
            .deletingLastPathComponent()                // …/Tests/NostromoKitTests
            .deletingLastPathComponent()                // …/Tests
            .deletingLastPathComponent()                // …/NostromoKit
            .appendingPathComponent("Sources/NostromoKit/Store/FocusGrouping.swift")
        return try String(contentsOf: url, encoding: .utf8)
    }
}

// MARK: - Labels, summaries and look-alikes (fix/ios-focus-row-names)
//
// The phone must name a focus the way the Mac does: the user's label first, the
// one-line session summary beneath it, the PR still outranking the summary, and
// the short id only as a last resort for rows that would otherwise look identical.

extension FocusGroupingTests {

    private func meta(
        _ tag: String,
        agent: String = "cody",
        project: String? = nil,
        org: String? = "Carefeed",
        label: String? = nil,
        summary: String? = nil
    ) -> FocusMeta {
        FocusMeta(
            tag: tag,
            displayName: agent.capitalized,
            agentName: agent,
            projectName: project,
            org: org,
            isBuiltIn: false,
            sessionSummary: summary,
            label: label
        )
    }

    private struct RowOut: Equatable {
        let label: String
        let secondary: String?
        let indented: Bool
    }

    private func rowsByTag(
        _ focuses: [FocusMeta],
        prFor: (String) -> (repo: String?, number: Int?) = { _ in (nil, nil) }
    ) -> [String: RowOut] {
        var out: [String: RowOut] = [:]
        for row in buildFocusRows(focuses, prFor: prFor) {
            if case let .focus(f, label, secondary, indented) = row {
                out[f.tag] = RowOut(label: label, secondary: secondary, indented: indented)
            }
        }
        return out
    }

    // MARK: Primary label

    /// Mutation: drop `label` from the primary (always use the default) -> every case here fails.
    func testALabelIsThePrimaryNameInEveryRowShape() {
        // single focus in its repo
        XCTAssertEqual(rowsByTag([meta("t1", project: "admin-portal", label: "ABC-123")])["t1"]?.label, "ABC-123")
        // claudia single-repo default is the bare repo name; a label still wins
        XCTAssertEqual(rowsByTag([meta("t2", agent: "claudia", project: "admin-portal", label: "Hotfix")])["t2"]?.label, "Hotfix")
        // pathless
        XCTAssertEqual(rowsByTag([meta("t3", agent: "cody", label: "Scratch")])["t3"]?.label, "Scratch")
        // repo group (two focuses), each named by its own label
        let group = rowsByTag([
            meta("g1", project: "nostromo", label: "Login flow"),
            meta("g2", project: "nostromo", label: "Billing"),
        ])
        XCTAssertEqual(group["g1"]?.label, "Login flow")
        XCTAssertEqual(group["g2"]?.label, "Billing")
        XCTAssertEqual(group["g1"]?.indented, true)
    }

    /// Mutation: use the raw label instead of `FocusLabel.normalized` -> the padded case fails.
    func testALabelIsNormalisedBeforeItIsShown() {
        XCTAssertEqual(rowsByTag([meta("t1", project: "admin-portal", label: "  Hotfix \n")])["t1"]?.label, "Hotfix")
        XCTAssertEqual(rowsByTag([meta("t2", label: "A\u{202E}B\u{200B}C")])["t2"]?.label, "ABC")
    }

    /// Mutation: treat any non-nil label as set (no blank check) -> every row here shows a blank name.
    func testABlankLabelFallsBackToTheDefaultName() {
        for raw in ["", "   ", "\n\t", "\u{200B}\u{01}\u{202E}"] as [String?] {
            let single = rowsByTag([meta("s", agent: "cody", project: "admin-portal", label: raw)])["s"]
            XCTAssertEqual(single?.label, "Cody in admin-portal", "single, label \(String(describing: raw))")
            let claudia = rowsByTag([meta("c", agent: "claudia", project: "admin-portal", label: raw)])["c"]
            XCTAssertEqual(claudia?.label, "admin-portal", "claudia single, label \(String(describing: raw))")
            let pathless = rowsByTag([meta("p", agent: "teri", label: raw)])["p"]
            XCTAssertEqual(pathless?.label, "Teri", "pathless, label \(String(describing: raw))")
            let group = rowsByTag([
                meta("g1", agent: "cody", project: "nostromo", label: raw),
                meta("g2", agent: "redd", project: "nostromo"),
            ])
            XCTAssertEqual(group["g1"]?.label, "Cody", "group, label \(String(describing: raw))")
            XCTAssertEqual(group["g2"]?.label, "Redd")
        }
    }

    // MARK: Secondary: summary, PR, never empty

    /// Mutation: only read the summary in repo groups (or ignore it) -> single/pathless cases fail.
    func testASessionSummaryIsTheSecondaryLineInEveryRowShape() {
        XCTAssertEqual(rowsByTag([meta("t1", project: "admin-portal", summary: "Fixing login")])["t1"]?.secondary, "Fixing login")
        XCTAssertEqual(rowsByTag([meta("t2", summary: "Planning the week")])["t2"]?.secondary, "Planning the week")
        let group = rowsByTag([
            meta("g1", project: "nostromo", summary: "Wiring the wire"),
            meta("g2", agent: "redd", project: "nostromo"),
        ])
        XCTAssertEqual(group["g1"]?.secondary, "Wiring the wire")
        XCTAssertEqual(group["g2"]?.secondary, FocusPRLabel.noPR)
    }

    /// Mutation: pass the raw summary through (no `oneLine`) -> the embedded newlines survive and this fails.
    func testAMultiLineSummaryIsCollapsedToOneLine() {
        let raw = "Fix login\nthen deploy\r\n\n  verify "
        let expected = "Fix login then deploy verify"
        XCTAssertEqual(rowsByTag([meta("t1", project: "admin-portal", summary: raw)])["t1"]?.secondary, expected)
        XCTAssertEqual(rowsByTag([meta("t2", summary: raw)])["t2"]?.secondary, expected)
        let group = rowsByTag([meta("g1", project: "nostromo", summary: raw), meta("g2", agent: "redd", project: "nostromo")])
        XCTAssertEqual(group["g1"]?.secondary, expected)
    }

    /// Mutation: a whitespace-only summary counts as present -> secondary is blank / look-alike tag is suppressed.
    func testABlankSummaryIsTreatedAsNoSummary() {
        XCTAssertEqual(rowsByTag([meta("t1", project: "admin-portal", summary: " \n ")])["t1"]?.secondary, FocusPRLabel.noPR)
        let group = rowsByTag([
            meta("aaaaaaaa-1", agent: "claudia", project: "nostromo", summary: "  "),
            meta("bbbbbbbb-2", agent: "claudia", project: "nostromo"),
        ])
        XCTAssertEqual(group["aaaaaaaa-1"]?.secondary, "aaaaaaaa")
        XCTAssertEqual(group["bbbbbbbb-2"]?.secondary, "bbbbbbbb")
    }

    /// Mutation: swap the precedence so the summary beats the PR -> fails.
    func testAPrBeatsASummaryAndALabelStillNamesTheRow() {
        let rows = rowsByTag(
            [meta("t1", project: "admin-portal", label: "ABC-1", summary: "Fixing login")],
            prFor: { _ in (repo: "Carefeed/admin-portal", number: 7) }
        )
        XCTAssertEqual(rows["t1"]?.label, "ABC-1")
        XCTAssertEqual(rows["t1"]?.secondary, "#7 · admin-portal")
    }

    /// Perri reviews a PR and is pathless: the PR is her secondary line; her name stays "Perri"
    /// unless labelled. Mutation: skip `prFor` on pathless rows -> fails.
    func testPerriWithAPrShowsThePrAndKeepsHerName() {
        let plain = rowsByTag(
            [meta("perri", agent: "perri", summary: "Reviewing")],
            prFor: { tag in tag == "perri" ? (repo: "Carefeed/nostromo", number: 42) : (nil, nil) }
        )
        XCTAssertEqual(plain["perri"]?.label, "Perri")
        XCTAssertEqual(plain["perri"]?.secondary, "#42 · nostromo")

        let labelled = rowsByTag(
            [meta("perri", agent: "perri", label: "Reviewer")],
            prFor: { _ in (repo: "Carefeed/nostromo", number: 42) }
        )
        XCTAssertEqual(labelled["perri"]?.label, "Reviewer")
        XCTAssertEqual(labelled["perri"]?.secondary, "#42 · nostromo")
    }

    // MARK: Look-alikes

    /// Mutation: drop the look-alike rule -> both secondaries become "No PR" and fail.
    func testIdenticalLookingFocusesInARepoGroupGetTheirShortIdPrefix() {
        let rows = rowsByTag([
            meta("aaaaaaaa-1111-2222", agent: "claudia", project: "nostromo"),
            meta("bbbbbbbb-3333-4444", agent: "claudia", project: "nostromo"),
        ])
        XCTAssertEqual(rows["aaaaaaaa-1111-2222"]?.secondary, "aaaaaaaa")
        XCTAssertEqual(rows["bbbbbbbb-3333-4444"]?.secondary, "bbbbbbbb")
        XCTAssertEqual(rows["aaaaaaaa-1111-2222"]?.label, "Claudia")
    }

    /// Same agent AND same (normalised) label is a look-alike. Mutation: compare raw labels -> fails;
    /// ignore the label in the key -> `testDifferentLabels...` fails instead.
    func testLookAlikesWithTheSameLabelGetTheShortIdPrefix() {
        let rows = rowsByTag([
            meta("aaaaaaaa-1111", agent: "cody", project: "nostromo", label: "Hotfix"),
            meta("bbbbbbbb-2222", agent: "cody", project: "nostromo", label: "  Hotfix "),
        ])
        XCTAssertEqual(rows["aaaaaaaa-1111"]?.secondary, "aaaaaaaa")
        XCTAssertEqual(rows["bbbbbbbb-2222"]?.secondary, "bbbbbbbb")
    }

    /// Mutation: key on agent only -> differently labelled rows get a tag and this fails.
    func testDifferentLabelsAreNotLookAlikes() {
        let rows = rowsByTag([
            meta("aaaaaaaa-1111", agent: "cody", project: "nostromo", label: "Hotfix"),
            meta("bbbbbbbb-2222", agent: "cody", project: "nostromo", label: "Refactor"),
            meta("cccccccc-3333", agent: "cody", project: "nostromo"),
        ])
        for tag in ["aaaaaaaa-1111", "bbbbbbbb-2222", "cccccccc-3333"] {
            XCTAssertEqual(rows[tag]?.secondary, FocusPRLabel.noPR, tag)
        }
    }

    /// A focus with a summary already differs from its twin; neither gets a tag.
    /// Mutation: count summarised rows in the look-alike key -> the bare twin gets a tag and this fails.
    func testASummaryMeansNoLookAlikeTag() {
        let rows = rowsByTag([
            meta("aaaaaaaa-1111", agent: "cody", project: "nostromo", summary: "Doing X"),
            meta("bbbbbbbb-2222", agent: "cody", project: "nostromo"),
        ])
        XCTAssertEqual(rows["aaaaaaaa-1111"]?.secondary, "Doing X")
        XCTAssertEqual(rows["bbbbbbbb-2222"]?.secondary, FocusPRLabel.noPR)
    }

    /// Different agents in one repo never look alike. Mutation: drop agent from the key -> fails.
    func testDifferentAgentsInARepoAreNotLookAlikes() {
        let rows = rowsByTag([
            meta("aaaaaaaa-1111", agent: "cody", project: "nostromo"),
            meta("bbbbbbbb-2222", agent: "redd", project: "nostromo"),
        ])
        XCTAssertEqual(rows["aaaaaaaa-1111"]?.secondary, FocusPRLabel.noPR)
        XCTAssertEqual(rows["bbbbbbbb-2222"]?.secondary, FocusPRLabel.noPR)
    }

    /// Single-focus repos and pathless rows never take a tag prefix. Mutation: apply the rule outside groups -> fails.
    func testLookAlikeTagsAreOnlyForRepoGroups() {
        let rows = rowsByTag([meta("aaaaaaaa-1111", agent: "claudia", project: "nostromo")])
        XCTAssertEqual(rows["aaaaaaaa-1111"]?.secondary, FocusPRLabel.noPR)
    }

    /// A PR still wins over the look-alike tag. Mutation: let the tag beat the PR -> fails.
    func testAPrBeatsTheLookAlikeTag() {
        let rows = rowsByTag(
            [
                meta("aaaaaaaa-1111", agent: "claudia", project: "nostromo"),
                meta("bbbbbbbb-2222", agent: "claudia", project: "nostromo"),
            ],
            prFor: { tag in tag == "aaaaaaaa-1111" ? (repo: "Carefeed/nostromo", number: 9) : (nil, nil) }
        )
        XCTAssertEqual(rows["aaaaaaaa-1111"]?.secondary, "#9 · nostromo")
        XCTAssertEqual(rows["bbbbbbbb-2222"]?.secondary, "bbbbbbbb")
    }

    // MARK: Unchanged behaviour (work hosts, never-empty)

    /// A work-host focus (pseudonymous tag, no label, no summary) renders exactly as before.
    /// Mutation: any change to the default name or the no-PR fallback -> fails.
    func testAWorkHostRowRendersExactlyAsBefore() {
        let single = rowsByTag([meta("7f3a9c2e1b4d", agent: "cody", project: "admin-portal")])["7f3a9c2e1b4d"]
        XCTAssertEqual(single, RowOut(label: "Cody in admin-portal", secondary: FocusPRLabel.noPR, indented: false))

        let pathless = rowsByTag([meta("0d8e5b6a7c91", agent: "fred")])["0d8e5b6a7c91"]
        XCTAssertEqual(pathless, RowOut(label: "Fred", secondary: FocusPRLabel.noPR, indented: false))
    }

    /// Mutation: let the new label/summary/tag paths return nil or "" -> fails (D6: row height is stable).
    func testSecondaryIsNeverNilOrEmptyWhateverTheLabelAndSummary() {
        var focuses: [FocusMeta] = []
        let labels: [String?] = [nil, "", "Hotfix"]
        let summaries: [String?] = [nil, "", " \n ", "Doing X"]
        var n = 0
        for l in labels { for s in summaries {
            n += 1
            focuses.append(meta("aaaaaaa\(n)-x", agent: "claudia", project: "nostromo", label: l, summary: s))
            focuses.append(meta("bbbbbbb\(n)-y", agent: "cody", project: "solo-\(n)", label: l, summary: s))
            focuses.append(meta("ccccccc\(n)-z", agent: "teri\(n)", label: l, summary: s))
        } }
        let rows = rowsByTag(focuses)
        XCTAssertEqual(rows.count, focuses.count, "sanity: every focus produced a row")
        for (tag, row) in rows {
            XCTAssertNotNil(row.secondary, tag)
            XCTAssertNotEqual(row.secondary, "", tag)
            XCTAssertFalse(row.label.isEmpty, tag)
        }
    }
}

// MARK: - Perri's run session is a built-in focus (PD2)
//
// The daemon runs Perri's queue review in a hidden `perri-run` session. It must never show up as
// a Session row of its own, and a Queue approval row raised by it is named "Perri", like her focus.

extension FocusGroupingTests {

    func testPerriRunIsABuiltInFocusWhateverItsAgentNameSays() {
        XCTAssertTrue(isBuiltInFocus(tag: "perri-run", agentName: "perri"))
        XCTAssertTrue(isBuiltInFocus(tag: "perri-run", agentName: "cody"))
        XCTAssertTrue(isBuiltInFocus(tag: " PERRI-RUN ", agentName: ""))
        // Only the exact tag: a user focus named like it is still a Session.
        XCTAssertFalse(isBuiltInFocus(tag: "perri-run-2", agentName: "cody"))
    }

    func testPerriRunIsNamedPerri() {
        XCTAssertEqual(builtInFocusName(tag: "perri-run"), "Perri")
        XCTAssertEqual(builtInFocusName(tag: " Perri-Run "), "Perri")
        XCTAssertNil(builtInFocusName(tag: "perri-run-2"))
    }
}
