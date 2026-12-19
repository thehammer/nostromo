// NostromoKit — HostedContentTests.swift
//
// What a satellite's Focuses and Perri frames become on the phone (W11 slice 2): the sections the
// views draw under a host scope. What these guard:
//   * focuses and PRs are keyed by (host, tag): a satellite's tag may equal the primary's and neither
//     side's row, session badge or PR label changes because of it;
//   * the host scope narrows the sections (work / personal / one host), the primary is first, then
//     hosts by name, and a Mac with nothing to show has no section;
//   * a section carries its Mac's name unless the scope is one Mac and one section is shown;
//   * rendering never asks about egress: the REAL work-shaped frames (pseudonymous tags and repos,
//     empty titles) render from the fields they carry and the fixed `PR #N · ...` phrase, with no
//     link and no invented org header, while the REAL personal frames show titles, authors, links
//     and org headers;
//   * only https links are links, and only `r-` plus eight lower-case hex is a pseudonymous repo;
//   * a host that is not connected is marked last-known.
//
// The fixtures are `tests/fixtures/hosts/*.json`, captured from the Rust daemon's redaction output.

import XCTest
@testable import NostromoKit

final class HostedContentTests: XCTestCase {

    // 2027-01-15T08:00:00Z
    private let now = Date(timeIntervalSince1970: 1_800_000_000)

    // MARK: - Fixtures

    private enum FixtureProblem: Error { case missing, wrongShape }

    private func fixture(_ name: String, _ kind: String) throws -> Data {
        var url = URL(fileURLWithPath: "\(#filePath)")
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url.appendPathComponent("tests/fixtures/hosts/\(name).\(kind).json")
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw FixtureProblem.missing
        }
        return try Data(contentsOf: url)
    }

    private func perriState(_ kind: String) throws -> HostedPerriState {
        guard case let .perriState(_, queue, current, _, _) = ServerMsg.decodeHosted(from: try fixture("perri_state", kind)).msg
        else {
            XCTFail("perri_state.\(kind).json did not decode as a perri_state frame")
            throw FixtureProblem.wrongShape
        }
        XCTAssertNil(current, "These fixtures carry no current PR")
        return HostedPerriState(queue: queue, currents: [:])
    }

    private func focusList(_ kind: String) throws -> [FocusMeta] {
        guard case let .focusRegistryUpdated(list) =
                ServerMsg.decodeHosted(from: try fixture("focus_registry_updated", kind)).msg else {
            XCTFail("focus_registry_updated.\(kind).json did not decode as a focus registry frame")
            throw FixtureProblem.wrongShape
        }
        return list
    }

    // MARK: - Builders

    private func entry(_ name: String, _ egress: HostEgress, primary: Bool = false, connected: Bool = true,
                       lastSeen: Date? = nil) -> HostEntry {
        HostEntry(name: name, egress: egress, isPrimary: primary, connected: connected, lastSeen: lastSeen)
    }

    /// The primary "Sendai", a work satellite "kobe", a personal satellite "studio": all connected.
    private var threeHosts: [HostEntry] {
        [entry("Sendai", .personal, primary: true), entry("kobe", .work), entry("studio", .personal)]
    }

    private func focus(_ tag: String, agent: String = "cody", project: String? = nil, org: String? = nil,
                       builtIn: Bool = false) -> FocusMeta {
        FocusMeta(tag: tag, displayName: agent.capitalized, agentName: agent, projectName: project, org: org,
                  isBuiltIn: builtIn, sessionSummary: nil)
    }

    private func session(_ tag: String, state: SessionState = .idle) -> SessionInfo {
        SessionInfo(tag: tag, agentName: "cody", viewName: "view", sessionId: nil, alive: true,
                    remoteControl: false, state: state, stopReason: nil, mcpBridgeConnected: nil)
    }

    private func snapshot(repo: String, number: Int) -> PrSnapshot {
        PrSnapshot(prNumber: number, repo: repo, title: "t", author: "a",
                   url: "https://github.com/\(repo)/pull/\(number)", diff: "", stale: false, error: nil,
                   ciChecks: [], additions: 1, deletions: 1, changedFiles: 1, headSha: "sha", diffTooLarge: false)
    }

    private func item(_ repo: String, _ number: Int, bucket: String = "needs_review", title: String = "",
                      author: String = "", url: String = "", changed: Int? = nil,
                      ci: CiState = .unknown, group: QueueGroup? = nil) -> PrQueueItem {
        PrQueueItem(repo: repo, number: number, title: title, author: author, bucket: bucket,
                    newActivity: false, url: url, ciState: ci, headSha: "", changedLines: changed, group: group)
    }

    private func curation(store: PerriQueueStore, counts: QueueCounts = QueueCounts()) -> PerriQueueCuration {
        PerriQueueCuration(revision: 3, counts: counts, store: store)
    }

    private func focusSections(primaryFocuses: [FocusMeta] = [],
                               primarySessions: [String: SessionInfo] = [:],
                               primaryPR: [String: (repo: String, number: Int)] = [:],
                               hostedFocuses: [String: [FocusMeta]] = [:],
                               hostedSessions: [String: [SessionInfo]] = [:],
                               hostedPerri: [String: HostedPerriState] = [:],
                               hosts: [HostEntry]? = nil,
                               scope: HostScope = .all) -> [FocusHostSection] {
        HostedFocuses.sections(
            primaryFocuses: primaryFocuses, primarySessions: primarySessions,
            primaryPR: { tag in
                if let pr = primaryPR[tag] { return (repo: pr.repo, number: pr.number) }
                return (repo: nil, number: nil)
            },
            hostedFocuses: hostedFocuses, hostedSessions: hostedSessions, hostedPerri: hostedPerri,
            hosts: hosts ?? threeHosts, scope: scope, now: now)
    }

    private func perriSections(_ hostedPerri: [String: HostedPerriState], hosts: [HostEntry]? = nil,
                               scope: HostScope = .all, includePrimary: Bool = false) -> [PerriHostSection] {
        HostedPerri.sections(hostedPerri: hostedPerri, hosts: hosts ?? threeHosts, scope: scope,
                             includePrimary: includePrimary, now: now)
    }

    private struct FocusLine { let meta: FocusMeta; let label: String; let secondary: String? }

    private func focusLines(_ rows: [FocusRow]) -> [FocusLine] {
        rows.compactMap {
            guard case let .focus(meta, label, secondary, _) = $0 else { return nil }
            return FocusLine(meta: meta, label: label, secondary: secondary)
        }
    }

    private func hasOrgHeader(_ rows: [FocusRow]) -> Bool {
        rows.contains { if case .orgHeader = $0 { return true } else { return false } }
    }

    private func onePerriHost(_ items: [PrQueueItem], host name: String = "kobe") -> [String: HostedPerriState] {
        [name: HostedPerriState(queue: items, currents: [:])]
    }

    // MARK: - Focuses: order, scope, emptiness

    func testFocusSectionsListThePrimaryFirstThenHostsByName() {
        let sections = focusSections(
            primaryFocuses: [focus("p1")],
            hostedFocuses: ["studio": [focus("s1")], "kobe": [focus("k1")]],
            hosts: [entry("studio", .personal), entry("kobe", .work), entry("Sendai", .personal, primary: true)])

        XCTAssertEqual(sections.map(\.host.name), ["Sendai", "kobe", "studio"])
        XCTAssertTrue(sections[0].host.isPrimary)
        XCTAssertEqual(focusLines(sections[0].rows).map(\.meta.tag), ["p1"])
        XCTAssertEqual(focusLines(sections[1].rows).map(\.meta.tag), ["k1"])
        XCTAssertEqual(focusLines(sections[2].rows).map(\.meta.tag), ["s1"])
    }

    func testAMacWithNoFocusesHasNoSection() {
        let sections = focusSections(
            primaryFocuses: [],
            hostedFocuses: ["kobe": [], "studio": [focus("s1")]])

        XCTAssertEqual(sections.map(\.host.name), ["studio"], "Neither the empty primary nor the empty kobe")
    }

    func testAHostWithFocusesButNoEntryInHostsIsNotShown() {
        let sections = focusSections(hostedFocuses: ["ghost": [focus("g1")]])
        XCTAssertTrue(sections.isEmpty, "Only Macs the phone knows of are sections")
    }

    func testTheScopeNarrowsTheFocusSections() {
        let hosts = threeHosts + [entry("amber", .work)]
        func names(_ scope: HostScope) -> [String] {
            focusSections(primaryFocuses: [focus("p1")],
                          hostedFocuses: ["kobe": [focus("k1")], "studio": [focus("s1")], "amber": [focus("a1")]],
                          hosts: hosts, scope: scope).map(\.host.name)
        }
        XCTAssertEqual(names(.all), ["Sendai", "amber", "kobe", "studio"])
        XCTAssertEqual(names(.work), ["amber", "kobe"], "Work: the work satellites, never the primary")
        XCTAssertEqual(names(.personal), ["Sendai", "studio"], "Personal: the primary and the personal satellites")
        XCTAssertEqual(names(.host("kobe")), ["kobe"])
        XCTAssertEqual(names(.host("Sendai")), ["Sendai"])
        XCTAssertEqual(names(.host("nobody")), [])
    }

    func testASatelliteFocusListWithDuplicateTagsKeepsTheLastEntryOnce() {
        let sections = focusSections(hostedFocuses: ["kobe": [focus("k1", agent: "first"), focus("k2", agent: "other"),
                                                              focus("k1", agent: "second")]])

        let lines = focusLines(sections[0].rows)
        XCTAssertEqual(lines.map(\.meta.tag).sorted(), ["k1", "k2"])
        XCTAssertEqual(lines.first { $0.meta.tag == "k1" }?.meta.agentName, "second")
    }

    // MARK: - Focuses: keyed by (host, tag)

    func testASatelliteFocusWithThePrimarysTagStaysInItsOwnSectionAndTheirPRLabelsDoNotMix() throws {
        let primary = focus("cody-1", agent: "cody", project: "admin-portal", org: "Carefeed")
        let satellite = focus("cody-1", agent: "claudia", project: "other-project", org: "Carefeed")

        let sections = focusSections(
            primaryFocuses: [primary],
            primaryPR: ["cody-1": (repo: "acme/web", number: 42)],
            hostedFocuses: ["kobe": [satellite]],
            hostedPerri: ["kobe": HostedPerriState(queue: [],
                                                   currents: ["cody-1": snapshot(repo: "acme/api", number: 7)])])

        XCTAssertEqual(sections.map(\.host.name), ["Sendai", "kobe"])
        let primaryLine = try XCTUnwrap(focusLines(sections[0].rows).first)
        let satelliteLine = try XCTUnwrap(focusLines(sections[1].rows).first)
        XCTAssertEqual(primaryLine.meta, primary, "The primary's focus is still the primary's")
        XCTAssertEqual(satelliteLine.meta, satellite)
        XCTAssertEqual(primaryLine.secondary, "#42 · web", "The primary's PR, not kobe's")
        XCTAssertEqual(satelliteLine.secondary, "#7 · api", "Kobe's PR, not the primary's")
    }

    func testAPRUnderReviewOnOneSideNeverShowsOnTheOthersFocusWithTheSameTag() throws {
        let primary = focus("cody-1")
        let satellite = focus("cody-1")

        let onlyPrimaryHasAPR = focusSections(
            primaryFocuses: [primary], primaryPR: ["cody-1": (repo: "acme/web", number: 42)],
            hostedFocuses: ["kobe": [satellite]])
        XCTAssertEqual(try XCTUnwrap(focusLines(onlyPrimaryHasAPR[0].rows).first).secondary, "#42 · web")
        XCTAssertEqual(try XCTUnwrap(focusLines(onlyPrimaryHasAPR[1].rows).first).secondary, FocusPRLabel.noPR)

        let onlyKobeHasAPR = focusSections(
            primaryFocuses: [primary], hostedFocuses: ["kobe": [satellite]],
            hostedPerri: ["kobe": HostedPerriState(queue: [], currents: ["cody-1": snapshot(repo: "acme/api", number: 7)])])
        XCTAssertEqual(try XCTUnwrap(focusLines(onlyKobeHasAPR[0].rows).first).secondary, FocusPRLabel.noPR)
        XCTAssertEqual(try XCTUnwrap(focusLines(onlyKobeHasAPR[1].rows).first).secondary, "#7 · api")
    }

    func testAnotherHostsPRForTheSameTagIsNotUsed() throws {
        let sections = focusSections(
            hostedFocuses: ["studio": [focus("cody-1")]],
            hostedPerri: ["kobe": HostedPerriState(queue: [],
                                                   currents: ["cody-1": snapshot(repo: "acme/api", number: 7)])])

        XCTAssertEqual(sections.map(\.host.name), ["studio"])
        XCTAssertEqual(try XCTUnwrap(focusLines(sections[0].rows).first).secondary, FocusPRLabel.noPR)
    }

    func testSessionsAreKeptPerSectionByTagSoASameTagSessionNeverCrossesOver() throws {
        let sections = focusSections(
            primaryFocuses: [focus("cody-1")],
            primarySessions: ["cody-1": session("cody-1", state: .midTurn), "only-primary": session("only-primary")],
            hostedFocuses: ["kobe": [focus("cody-1")]],
            hostedSessions: ["kobe": [session("cody-1", state: .awaitingPermission), session("only-kobe")]])

        let primary = try XCTUnwrap(sections.first { $0.host.isPrimary })
        let kobe = try XCTUnwrap(sections.first { $0.host.name == "kobe" })
        XCTAssertEqual(primary.sessions["cody-1"]?.state, .midTurn, "The primary's row shows the primary's session")
        XCTAssertEqual(kobe.sessions["cody-1"]?.state, .awaitingPermission, "Kobe's row shows kobe's session")
        XCTAssertNil(primary.sessions["only-kobe"])
        XCTAssertNil(kobe.sessions["only-primary"])
        XCTAssertNotNil(primary.sessions["only-primary"])
        XCTAssertNotNil(kobe.sessions["only-kobe"])
    }

    func testAnotherHostsSessionsDoNotShowOnASatellitesRow() throws {
        let sections = focusSections(
            hostedFocuses: ["kobe": [focus("cody-1")]],
            hostedSessions: ["studio": [session("cody-1", state: .midTurn)]])

        XCTAssertTrue(try XCTUnwrap(sections.first).sessions.isEmpty)
    }

    // MARK: - Focuses: the Mac's name

    func testASingleHostScopeWithOneSectionHasNoTitle() {
        let sections = focusSections(hostedFocuses: ["kobe": [focus("k1")]], scope: .host("kobe"))
        XCTAssertEqual(sections.count, 1)
        XCTAssertNil(sections[0].title)
    }

    func testTheTitleIsAlwaysSetForAllWorkAndPersonalEvenWithOneSection() {
        let all = focusSections(hostedFocuses: ["kobe": [focus("k1")]], scope: .all)
        XCTAssertEqual(all.map(\.title), ["kobe"])

        let work = focusSections(hostedFocuses: ["kobe": [focus("k1")]], scope: .work)
        XCTAssertEqual(work.map(\.title), ["kobe"])

        let personal = focusSections(primaryFocuses: [focus("p1")], scope: .personal)
        XCTAssertEqual(personal.map(\.title), ["Sendai"])
    }

    func testEverySectionIsTitledWithItsMacsNameWhenSeveralAreShown() {
        let sections = focusSections(primaryFocuses: [focus("p1")], hostedFocuses: ["kobe": [focus("k1")]])
        XCTAssertEqual(sections.map(\.title), ["Sendai", "kobe"])
    }

    // MARK: - Focuses: the real fixtures

    func testTheRealWorkFocusRegistryRendersWithoutAnInventedOrgHeader() throws {
        let list = try focusList("work")

        let sections = focusSections(hostedFocuses: ["kobe": list], scope: .host("kobe"))

        let rows = try XCTUnwrap(sections.first).rows
        XCTAssertFalse(hasOrgHeader(rows), "A host that told us nothing of orgs gets no org header: \(rows)")
        let lines = focusLines(rows)
        XCTAssertEqual(lines.map(\.meta.tag), ["f-48a0007a", "f-70e15afe"],
                       "The host's built-in Perri is not a Sessions row; the others go by agent")
        XCTAssertEqual(lines.map(\.label), ["Cody", "Other"])
        XCTAssertTrue(lines.allSatisfy { $0.secondary == FocusPRLabel.noPR })
    }

    func testTheRealPersonalFocusRegistryKeepsItsOrgHeadersAndProjects() throws {
        let list = try focusList("personal")

        let sections = focusSections(hostedFocuses: ["studio": list], scope: .host("studio"))

        let rows = try XCTUnwrap(sections.first).rows
        XCTAssertEqual(rows.map(\.id),
                       ["org:CAREFEED", "focus:cody-1a2b3c4d", "org:PERSONAL", "focus:claudia-9e8d7c6b"])
        XCTAssertEqual(focusLines(rows).map(\.label), ["Cody in admin-portal", "nostromo"])
    }

    func testOneFocusWithAnOrgIsEnoughForTheOrgHeadersToStay() {
        let list = [focus("f-1", agent: "cody"), focus("f-2", agent: "other", org: "Carefeed")]
        let rows = focusSections(hostedFocuses: ["kobe": list], scope: .host("kobe"))[0].rows
        XCTAssertTrue(hasOrgHeader(rows))
    }

    func testOneFocusWithAProjectNameIsEnoughForTheOrgHeadersToStay() {
        let list = [focus("f-1", agent: "cody", project: "admin-portal")]
        let rows = focusSections(hostedFocuses: ["kobe": list], scope: .host("kobe"))[0].rows
        XCTAssertTrue(rows.map(\.id).contains("org:CAREFEED"), "\(rows)")
    }

    func testThePrimarysOwnListKeepsItsOrgHeadersEvenWhenNoneHasAnOrg() {
        // The "no invented header" rule is for a satellite that sent no org information; the primary's
        // list is drawn as it always has been.
        let rows = focusSections(primaryFocuses: [focus("p1")])[0].rows
        XCTAssertTrue(hasOrgHeader(rows))
    }

    func testThePrimarysBuiltInFocusesAreNotListedButAnOrdinaryOneIs() {
        let builtIns = [focus("fred", agent: "fred", builtIn: true), focus("teri", agent: "teri", builtIn: true),
                        focus("mother", agent: "mother", builtIn: true), focus("perri", agent: "perri", builtIn: true),
                        focus("huey", agent: "huey", builtIn: true), focus("teri-picks", agent: "teri", builtIn: true)]
        let sections = focusSections(primaryFocuses: builtIns + [focus("f-1")])
        XCTAssertEqual(focusLines(sections[0].rows).map(\.meta.tag), ["f-1"])
        XCTAssertTrue(focusSections(primaryFocuses: builtIns).isEmpty, "only built-ins: no section at all")
    }

    func testAFocusReviewingAPRShowsItFromTheHostsPerriState() throws {
        let list = try focusList("personal")
        let current = snapshot(repo: "carefeed/admin-portal", number: 4821)

        let sections = focusSections(hostedFocuses: ["studio": list],
                                     hostedPerri: ["studio": HostedPerriState(queue: [],
                                                                              currents: ["cody-1a2b3c4d": current])],
                                     scope: .host("studio"))

        let lines = focusLines(try XCTUnwrap(sections.first).rows)
        XCTAssertEqual(lines.first { $0.meta.tag == "cody-1a2b3c4d" }?.secondary, "#4821 · admin-portal")
        XCTAssertNil(lines.first { $0.meta.tag == "perri" }, "the host's built-in Perri is not a Sessions row")
    }

    // MARK: - Last known

    func testAFocusSectionOfAHostThatIsNotConnectedIsLastKnown() throws {
        let seen = now.addingTimeInterval(-300)
        let hosts = [entry("Sendai", .personal, primary: true),
                     entry("kobe", .work, connected: false, lastSeen: seen),
                     entry("studio", .personal, connected: false, lastSeen: nil)]

        let sections = focusSections(primaryFocuses: [focus("p1")],
                                     hostedFocuses: ["kobe": [focus("k1")], "studio": [focus("s1")]], hosts: hosts)

        let primary = try XCTUnwrap(sections.first { $0.host.isPrimary })
        let kobe = try XCTUnwrap(sections.first { $0.host.name == "kobe" })
        let studio = try XCTUnwrap(sections.first { $0.host.name == "studio" })
        XCTAssertFalse(primary.isLastKnown)
        XCTAssertNil(primary.lastKnownLabel)
        XCTAssertTrue(kobe.isLastKnown)
        XCTAssertTrue(try XCTUnwrap(kobe.lastKnownLabel).hasPrefix("Last seen "))
        XCTAssertTrue(studio.isLastKnown)
        XCTAssertEqual(studio.lastKnownLabel, "Last known")
    }

    // MARK: - Perri: the real work-shaped frame

    func testTheRealWorkPerriStateRendersFromFixedPhrasesWithNoLink() throws {
        let state = try perriState("work")

        let sections = perriSections(["kobe": state], scope: .host("kobe"))

        let section = try XCTUnwrap(sections.first)
        XCTAssertEqual(sections.count, 1)
        XCTAssertEqual(section.rows.map(\.text),
                       ["PR #4821 · medium change · 3 waiting",
                        "PR #77 · small change · 3 waiting",
                        "PR #5 · large change · 3 waiting"],
                       "Size words from changed_lines, three PRs waiting, in the order the host sent them")
        XCTAssertEqual(section.rows.map(\.section), [.needsYou, .needsYou, .needsYou],
                       "The frame names no group, so every row needs the operator")
        XCTAssertEqual(section.rows.map(\.secondary), ["r-a9c56c1a", "r-36a621b5", "r-a9c56c1a"],
                       "The repository token is all there is to show")
        XCTAssertTrue(section.rows.allSatisfy { $0.isPseudonymous })
        XCTAssertTrue(section.rows.allSatisfy { $0.url == nil }, "A pseudonymous PR has nowhere to link to")
        XCTAssertEqual(Set(section.rows.map(\.id)).count, 3, "Each row has its own identity")
        XCTAssertTrue(section.rows.allSatisfy { $0.id.hasPrefix("kobe|") })
        XCTAssertTrue(section.rows.allSatisfy { $0.ciState == .unknown })
    }

    // MARK: - Perri: the daemon's groups, in the fixed block order

    func testAFrameWithNoGroupPutsEveryRowInNeedsYouInTheOrderTheHostSent() throws {
        let queue = [item("acme/web", 9, bucket: "dependabot", title: "nine"),
                     item("acme/web", 4, bucket: "changes_req", title: "four"),
                     item("acme/api", 4, bucket: "requested", title: "api four")]

        let section = try XCTUnwrap(perriSections(onePerriHost(queue), scope: .host("kobe")).first)

        XCTAssertEqual(section.groups.map(\.section), [.needsYou])
        XCTAssertEqual(section.rows.map(\.text), ["nine", "four", "api four"],
                       "No client re-grouping by bucket and no sorting by number")
        XCTAssertEqual(section.needsYou.count, 3)
    }

    func testRowsAreBlockedInTheFixedOrderAndKeepTheHostsOrderWithinABlock() throws {
        let queue = [
            item("acme/web", 70, title: "checks", group: .ciNotReady),
            item("acme/web", 60, title: "ignored", group: .ignored),
            item("acme/web", 50, title: "held a", group: .held),
            item("acme/web", 40, title: "deferred", group: .deferred),
            item("acme/web", 30, title: "waiting", group: .awaitingAuthor),
            item("acme/web", 35, title: "approved", group: .approvedReplies),
            item("acme/web", 20, title: "bump", group: .bumpsReady),
            item("acme/web", 10, title: "needs b", group: .needsYou),
            item("acme/web", 55, title: "held b", group: .held),
            item("acme/web", 5, title: "needs a", group: .needsYou),
        ]

        let section = try XCTUnwrap(perriSections(onePerriHost(queue), scope: .host("kobe")).first)

        XCTAssertEqual(section.groups.map(\.section),
                       [.needsYou, .bumpsReady, .awaitingAuthor, .approvedReplies, .held, .parked, .checks])
        XCTAssertEqual(section.rows.map(\.text),
                       ["needs b", "needs a", "bump", "waiting", "approved", "held a", "held b", "ignored", "deferred", "checks"],
                       "Deferred and ignored share one block, in the host's order, and no block sorts by number")
        XCTAssertEqual(section.groups.map(\.title),
                       ["Needs you", "Bumps ready to approve together", "Waiting on author", "Approved, replies", "Held",
                        "Deferred / ignored", "Checks failing or pending"])
        XCTAssertEqual(section.groups.map { $0.rows.count }, [2, 1, 1, 1, 2, 2, 1])
    }

    func testABlockWithNoRowsIsLeftOut() throws {
        let queue = [item("acme/web", 1, group: .held), item("acme/web", 2, group: .needsYou)]

        let section = try XCTUnwrap(perriSections(onePerriHost(queue), scope: .host("kobe")).first)

        XCTAssertEqual(section.groups.map(\.section), [.needsYou, .held])
    }

    func testARowInAGroupThisBuildDoesNotKnowIsInNeedsYouAndNeverCollapsed() throws {
        let queue = [item("acme/web", 1, title: "future", group: .unknown), item("acme/web", 2, title: "held", group: .held)]

        let section = try XCTUnwrap(perriSections(onePerriHost(queue), scope: .host("kobe")).first)

        XCTAssertEqual(section.rows.map(\.text), ["future", "held"])
        XCTAssertEqual(section.rows.map(\.section), [.needsYou, .held])
    }

    func testTheRowsThePrimaryKeepsOutOfNeedsYouAreListedBesideTheOnesItShows() throws {
        // A satellite's `queue` holds Needs you and Bumps ready; `hidden` holds the rest.
        let state = HostedPerriState(
            queue: [item("acme/web", 1, title: "needs", group: .needsYou)],
            hidden: [item("acme/web", 2, title: "waiting", group: .awaitingAuthor),
                     item("acme/web", 3, title: "parked", group: .deferred)])

        let section = try XCTUnwrap(perriSections(["kobe": state], scope: .host("kobe")).first)

        XCTAssertEqual(section.rows.map(\.text), ["needs", "waiting", "parked"])
        XCTAssertEqual(section.groups.map(\.section), [.needsYou, .awaitingAuthor, .parked])
    }

    func testAHostWhoseOnlyRowsAreHiddenStillHasASection() throws {
        let state = HostedPerriState(queue: [], hidden: [item("acme/web", 2, title: "waiting", group: .awaitingAuthor)])

        let sections = perriSections(["kobe": state], scope: .host("kobe"))

        XCTAssertEqual(sections.map(\.host.name), ["kobe"])
        XCTAssertTrue(try XCTUnwrap(sections.first).needsYou.isEmpty)
    }

    // MARK: - Perri: read-only, and the header line

    func testASatelliteSectionIsWritableOnlyWhenItsStoreIsReplica() throws {
        func section(_ curation: PerriQueueCuration?) throws -> PerriHostSection {
            let state = HostedPerriState(queue: [item("acme/web", 1, group: .needsYou)], curation: curation)
            return try XCTUnwrap(perriSections(["kobe": state], scope: .host("kobe")).first)
        }

        XCTAssertTrue(try section(curation(store: .off)).isReadOnly, "a work Mac shows the queue and changes nothing")
        XCTAssertTrue(try section(nil).isReadOnly, "a frame that says nothing about its store is not written to")
        XCTAssertFalse(try section(curation(store: .replica)).isReadOnly)
        XCTAssertTrue(try section(curation(store: .home)).isReadOnly, "a satellite that keeps its own states is not written to from here")
    }

    func testASatelliteWithAMissingOrUnknownStoreIsReadOnly() throws {
        for json in [#"{"revision":1,"counts":{}}"#, #"{"revision":1,"counts":{},"store":"mystery"}"#] {
            let decoded = try JSONDecoder().decode(PerriQueueCuration.self, from: Data(json.utf8))
            let state = HostedPerriState(queue: [item("acme/web", 1, group: .needsYou)], curation: decoded)
            let section = try XCTUnwrap(perriSections(["kobe": state], scope: .host("kobe")).first)
            XCTAssertTrue(section.isReadOnly, json)
        }
    }

    func testTheHeaderLineComesFromTheHostsOwnCountsWhenItSentThem() throws {
        let counts = QueueCounts(needsYou: 2, bumpsReady: 1, awaitingAuthor: 5, held: 5, deferred: 0, ignored: 0,
                                 ciNotReady: 1)
        // One row only: the counts, not the rows, are what the header says.
        let state = HostedPerriState(queue: [item("acme/web", 1, group: .needsYou)],
                                     curation: curation(store: .replica, counts: counts))

        let section = try XCTUnwrap(perriSections(["kobe": state], scope: .host("kobe")).first)

        XCTAssertEqual(section.headerLine, "2 need you · 1 bump ready · 5 waiting on author · 5 held · 1 checks failing")
    }

    func testTheHeaderLineIsCountedFromTheRowsWhenTheHostSentNoCounts() throws {
        let queue = [item("acme/web", 1, group: .needsYou),
                     item("acme/web", 2, group: .needsYou),
                     item("acme/web", 3, group: .bumpsReady),
                     item("acme/web", 4, group: .awaitingAuthor),
                     item("acme/web", 10, group: .approvedReplies),
                     item("acme/web", 5, group: .held),
                     item("acme/web", 6, group: .deferred),
                     item("acme/web", 7, group: .ignored),
                     item("acme/web", 8, group: .ciNotReady),
                     item("acme/web", 9, group: nil)]

        let section = try XCTUnwrap(perriSections(onePerriHost(queue), scope: .host("kobe")).first)

        XCTAssertEqual(section.headerLine,
                       "3 need you · 1 bump ready · 1 waiting on author · 1 approved with replies · 1 held · 2 deferred or ignored · 1 checks failing",
                       "A row with no group counts as needing you")
    }

    func testTheWaitingCountIsEveryUniquePRInTheQueueNotTheBucket() throws {
        let queue = [
            item("acme/web", 1, bucket: "requested", changed: 10),
            item("acme/web", 2, bucket: "needs_review"),
            item("acme/web", 3, bucket: "needs_review", changed: 1_000),
            item("acme/web", 4, bucket: "dependabot", changed: 400),
        ]

        let rows = try XCTUnwrap(perriSections(onePerriHost(queue), scope: .host("kobe")).first).rows

        XCTAssertEqual(rows.map(\.text),
                       ["PR #1 · small change · 4 waiting",
                        "PR #2 · 4 waiting",
                        "PR #3 · large change · 4 waiting",
                        "PR #4 · medium change · 4 waiting"],
                       "No size phrase when the frame carried no size")
    }

    // MARK: - Perri: the real personal frame

    func testTheRealPersonalPerriStateShowsTitlesAuthorsAndLinks() throws {
        let state = try perriState("personal")

        let section = try XCTUnwrap(perriSections(["studio": state], scope: .host("studio")).first)

        XCTAssertEqual(section.rows.map(\.text), ["Add referral export", "Fix refund rounding", "Bump axios"],
                       "In the order the host sent them")
        XCTAssertEqual(section.rows.map(\.secondary),
                       ["carefeed/admin-portal · alice", "carefeed/payments · bob",
                        "carefeed/admin-portal · dependabot[bot]"])
        XCTAssertEqual(section.rows.map(\.url),
                       [URL(string: "https://github.com/carefeed/admin-portal/pull/4821"),
                        URL(string: "https://github.com/carefeed/payments/pull/77"),
                        URL(string: "https://github.com/carefeed/admin-portal/pull/5")])
        XCTAssertTrue(section.rows.allSatisfy { !$0.isPseudonymous })
        XCTAssertTrue(section.rows.allSatisfy { $0.ciState == .success })
        XCTAssertEqual(section.groups.map(\.section), [.needsYou])
    }

    func testAnEmptyTitleBecomesTheFixedPhraseEvenForAPersonalHostAndATitleIsShownEvenForAPseudonymousRepo() throws {
        let queue = [
            item("acme/web", 1, bucket: "requested", title: "", changed: 12),
            item("r-a9c56c1a", 2, bucket: "needs_review", title: "A real title"),
        ]

        let rows = try XCTUnwrap(perriSections(onePerriHost(queue, host: "studio"), scope: .host("studio")).first).rows

        XCTAssertEqual(rows.map(\.text), ["PR #1 · small change · 2 waiting", "A real title"],
                       "Rendering follows the fields the frame carries, not the host's egress")
    }

    func testTheAuthorIsLeftOutOfTheSecondaryLineWhenThereIsNone() throws {
        let queue = [item("acme/web", 1, title: "t", author: ""), item("acme/web", 2, title: "t", author: "alice")]

        let rows = try XCTUnwrap(perriSections(onePerriHost(queue), scope: .host("kobe")).first).rows

        XCTAssertEqual(rows.map(\.secondary), ["acme/web", "acme/web · alice"])
    }

    func testARowWithNeitherRepositoryNorAuthorHasNoSecondaryLine() throws {
        let queue = [item("", 1, title: "t", author: "")]
        let rows = try XCTUnwrap(perriSections(onePerriHost(queue), scope: .host("kobe")).first).rows
        XCTAssertNil(rows[0].secondary)
    }

    // MARK: - Perri: links

    func testOnlyAnHttpsLinkIsALink() throws {
        let cases: [(url: String, expected: String?)] = [
            ("https://github.com/acme/web/pull/1", "https://github.com/acme/web/pull/1"),
            ("HTTPS://github.com/acme/web/pull/1", "HTTPS://github.com/acme/web/pull/1"),
            ("http://github.com/acme/web/pull/1", nil),
            ("", nil),
            ("javascript:alert(1)", nil),
            ("ftp://github.com/acme/web/pull/1", nil),
            ("github.com/acme/web/pull/1", nil),
            ("file:///etc/passwd", nil),
        ]
        for entry in cases {
            let queue = [item("acme/web", 1, title: "t", url: entry.url)]
            let row = try XCTUnwrap(perriSections(onePerriHost(queue), scope: .host("kobe")).first).rows[0]
            XCTAssertEqual(row.url?.absoluteString, entry.expected, "url \"\(entry.url)\"")
        }
    }

    func testAPseudonymousRepositoryNeverGetsALinkEvenWhenTheFrameCarriesAnHttpsUrl() throws {
        let queue = [item("r-a9c56c1a", 1, title: "t", url: "https://github.com/acme/web/pull/1"),
                     item("r-A9C56C1A", 2, title: "t", url: "https://github.com/acme/web/pull/2")]

        let rows = try XCTUnwrap(perriSections(onePerriHost(queue), scope: .host("kobe")).first).rows

        XCTAssertNil(rows[0].url)
        XCTAssertTrue(rows[0].isPseudonymous)
        XCTAssertNotNil(rows[1].url, "Not exactly the token shape, so it is a repository name like any other")
        XCTAssertFalse(rows[1].isPseudonymous)
    }

    // MARK: - Perri: the token shape

    func testOnlyRDashAndEightLowerCaseHexIsPseudonymous() {
        let cases: [(repo: String, expected: Bool)] = [
            ("r-a9c56c1a", true),
            ("r-00000000", true),
            ("r-ffffffff", true),
            ("r-A9C56C1A", false),
            ("r-a9c56c1", false),
            ("r-a9c56c1ab", false),
            ("r-a9c56c1g", false),
            ("r-a9c56c1 ", false),
            ("r-", false),
            ("R-a9c56c1a", false),
            ("a9c56c1a", false),
            ("x-a9c56c1a", false),
            ("r_a9c56c1a", false),
            ("acme/web", false),
            ("", false),
        ]
        for entry in cases {
            XCTAssertEqual(HostedPerri.isPseudonymousRepo(entry.repo), entry.expected, "repo \"\(entry.repo)\"")
        }
    }

    // MARK: - Perri: duplicates

    func testAPrAHostListsTwiceAppearsOnceAndTheCountIsOfDistinctPrs() throws {
        let queue = [item("acme/web", 1, bucket: "requested", title: ""),
                     item("acme/web", 1, bucket: "requested", title: ""),
                     item("acme/web", 2, bucket: "requested", title: "")]

        let rows = try XCTUnwrap(perriSections(onePerriHost(queue), scope: .host("kobe")).first).rows

        XCTAssertEqual(rows.map(\.text), ["PR #1 · 2 waiting", "PR #2 · 2 waiting"],
                       "One row for the duplicate, and the count is of distinct PRs")
        XCTAssertEqual(Set(rows.map(\.id)).count, rows.count)
    }

    func testAPrListedInTwoBucketsOrInQueueAndHiddenAppearsOnceAndTheSameNumberInTwoReposStaysSeparate() throws {
        let queue = [item("acme/web", 1, bucket: "requested", title: "a"),
                     item("acme/web", 1, bucket: "needs_review", title: "b"),
                     item("acme/api", 1, bucket: "requested", title: "c")]
        let state = HostedPerriState(queue: queue, hidden: [item("acme/api", 1, title: "c again", group: .held)])

        let rows = try XCTUnwrap(perriSections(["kobe": state], scope: .host("kobe")).first).rows

        XCTAssertEqual(rows.map(\.text), ["a", "c"], "The first listing of a PR wins, whichever bucket or list it is in")
        XCTAssertEqual(Set(rows.map(\.id)).count, 2, "Distinct identities, so a list can show both")
    }

    // MARK: - Perri: who is listed

    func testThePrimarysPerriStateIsNotPartOfTheHostedSections() {
        let sections = perriSections(["Sendai": HostedPerriState(queue: [item("acme/web", 1, title: "t")], currents: [:]),
                                      "kobe": HostedPerriState(queue: [item("acme/web", 2, title: "t")], currents: [:])])

        XCTAssertEqual(sections.map(\.host.name), ["kobe"], "The Perri tab draws the primary's own queue itself")
    }

    func testTheScopeNarrowsThePerriSections() {
        let queue = [item("acme/web", 1, title: "t")]
        let all = ["kobe": HostedPerriState(queue: queue, currents: [:]),
                   "studio": HostedPerriState(queue: queue, currents: [:])]
        XCTAssertEqual(perriSections(all, scope: .all).map(\.host.name), ["kobe", "studio"])
        XCTAssertEqual(perriSections(all, scope: .work).map(\.host.name), ["kobe"])
        XCTAssertEqual(perriSections(all, scope: .personal).map(\.host.name), ["studio"])
        XCTAssertEqual(perriSections(all, scope: .host("studio")).map(\.host.name), ["studio"])
        XCTAssertEqual(perriSections(all, scope: .host("Sendai")).map(\.host.name), [])
        XCTAssertEqual(perriSections(all, scope: .host("nobody")).map(\.host.name), [])
    }

    func testAHostWithNoRowsHasNoPerriSection() {
        let sections = perriSections([
            "kobe": HostedPerriState(queue: [], currents: ["f-1": snapshot(repo: "acme/web", number: 1)]),
            "studio": HostedPerriState(queue: [item("acme/web", 1, title: "t")], currents: [:]),
        ])
        XCTAssertEqual(sections.map(\.host.name), ["studio"], "A current PR alone is not a queue row")
    }

    func testAHostWithQueueRowsButNoEntryInHostsHasNoPerriSection() {
        XCTAssertTrue(perriSections(onePerriHost([item("acme/web", 1, title: "t")], host: "ghost")).isEmpty)
    }

    // MARK: - Perri: the Mac's name

    func testAPerriSectionIsTitledUnlessTheScopeIsOneMacAndOnlyOneMacShowsRows() {
        let queue = [item("acme/web", 1, title: "t")]
        let one = onePerriHost(queue)
        let two = ["kobe": HostedPerriState(queue: queue, currents: [:]),
                   "studio": HostedPerriState(queue: queue, currents: [:])]

        XCTAssertEqual(perriSections(one, scope: .host("kobe")).map(\.title), [nil])
        XCTAssertEqual(perriSections(one, scope: .all).map(\.title), ["kobe"], "All always names the Mac")
        XCTAssertEqual(perriSections(one, scope: .work).map(\.title), ["kobe"], "Work always names the Mac")
        XCTAssertEqual(perriSections(two, scope: .all).map(\.title), ["kobe", "studio"])
        XCTAssertEqual(perriSections(one, scope: .host("kobe"), includePrimary: true).map(\.title), ["kobe"],
                       "The primary's queue is drawn beside it, so two Macs show rows")
    }

    func testAPerriSectionOfAHostThatIsNotConnectedIsLastKnown() throws {
        let queue = [item("acme/web", 1, title: "t")]
        let hosts = [entry("Sendai", .personal, primary: true),
                     entry("kobe", .work, connected: false, lastSeen: now.addingTimeInterval(-120)),
                     entry("studio", .personal, connected: true)]

        let sections = perriSections(["kobe": HostedPerriState(queue: queue, currents: [:]),
                                      "studio": HostedPerriState(queue: queue, currents: [:])], hosts: hosts)

        let kobe = try XCTUnwrap(sections.first { $0.host.name == "kobe" })
        let studio = try XCTUnwrap(sections.first { $0.host.name == "studio" })
        XCTAssertTrue(kobe.isLastKnown)
        XCTAssertTrue(try XCTUnwrap(kobe.lastKnownLabel).hasPrefix("Last seen "))
        XCTAssertFalse(studio.isLastKnown)
        XCTAssertNil(studio.lastKnownLabel)
    }

    // MARK: - Built-in focuses are not Sessions

    func testBuiltInsByTagAndByBareAgentAreOmittedAndOthersRemain() {
        let focuses = [
            focus("teri", agent: "teri"), focus("huey-run", agent: "cody"), focus("teri-picks", agent: "cody"),
            focus("f-1", agent: "x:Perri"), focus("f-2", agent: " Mother "), focus("fred", agent: "cody"),
            focus("cody-1", agent: "cody"), focus("f-3", agent: "perri-lens"),
        ]
        let sections = HostedFocuses.sections(
            primaryFocuses: [], primarySessions: [:], primaryPR: { _ in (nil, nil) },
            hostedFocuses: ["kobe": focuses], hostedSessions: [:], hostedPerri: [:],
            hosts: threeHosts, scope: .all, now: now)

        let tags = sections.flatMap { $0.rows }.compactMap { row -> String? in
            if case let .focus(meta, _, _, _) = row { return meta.tag } else { return nil }
        }
        XCTAssertEqual(Set(tags), ["cody-1", "f-3"])
    }

    func testAPrimaryWhoseOnlyFocusIsABuiltInHasNoSection() {
        let sections = HostedFocuses.sections(
            primaryFocuses: [focus("teri", agent: "teri")], primarySessions: [:],
            primaryPR: { _ in (nil, nil) }, hostedFocuses: [:], hostedSessions: [:], hostedPerri: [:],
            hosts: threeHosts, scope: .all, now: now)
        XCTAssertTrue(sections.isEmpty)
    }

    func testAHostWhoseOnlyFocusesAreBuiltInsHasNoSection() {
        let sections = HostedFocuses.sections(
            primaryFocuses: [], primarySessions: [:], primaryPR: { _ in (nil, nil) },
            hostedFocuses: ["kobe": [focus("teri", agent: "teri"), focus("mother", agent: "mother")]],
            hostedSessions: [:], hostedPerri: [:], hosts: threeHosts, scope: .all, now: now)
        XCTAssertTrue(sections.isEmpty)
    }

    func testIsBuiltInFocusMatchesTheDaemonsRule() {
        XCTAssertTrue(isBuiltInFocus(tag: " TERI ", agentName: "cody"))
        XCTAssertTrue(isBuiltInFocus(tag: "x", agentName: "plugin:Perri"))
        XCTAssertTrue(isBuiltInFocus(tag: "x", agentName: "a:b: huey "))
        XCTAssertFalse(isBuiltInFocus(tag: "huey-2", agentName: "cody"))
        XCTAssertFalse(isBuiltInFocus(tag: "x", agentName: "perri:cody"))
        XCTAssertFalse(isBuiltInFocus(tag: "x", agentName: ""))
    }
}
