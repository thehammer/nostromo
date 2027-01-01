// NostromoKit — NewSessionFormTests.swift
//
// The pure half of "New session" on a phone: which Macs are offered, and what the form holds. What these
// guard:
//   * only personal satellites are listed; one that cannot be used now is listed with its reason;
//   * the form offers exactly what the daemon sent, starting on its default agent;
//   * what was left alone is asked for as absent;
//   * a reload keeps what is still offered and says what went away.

import XCTest
@testable import NostromoKit

final class NewSessionHostsTests: XCTestCase {

    private func entry(_ name: String, egress: HostEgress = .personal, primary: Bool = false,
                       connected: Bool = true) -> HostEntry {
        HostEntry(name: name, egress: egress, isPrimary: primary, connected: connected)
    }

    private func card(_ host: String, _ gate: NewSessionGate = .open,
                      supported: Bool = true) -> DeviceSessionsCardWire {
        DeviceSessionsCardWire(host: host, supported: supported, gate: gate)
    }

    private func list(_ hosts: [HostEntry], cards: [DeviceSessionsCardWire] = [],
                      accepted: [String] = []) -> [NewSessionHost] {
        var byHost: [String: DeviceSessionsCardWire] = [:]
        for card in cards { byHost[card.host ?? ""] = card }
        return NewSessionHosts.list(hosts: hosts, cards: byHost, accepted: accepted)
    }

    /// One Mac in each state, by name.
    private var mixed: [NewSessionHost] {
        list([entry("ready"), entry("gone", connected: false), entry("old"), entry("off"), entry("stranger")],
             cards: [card("ready"), card("gone"), card("off", .switchedOff), card("stranger")],
             accepted: ["ready", "gone", "old", "off"])
    }

    func testEveryPersonalSatelliteIsListedByNameWithItsState() {
        XCTAssertEqual(mixed.map(\.name), ["gone", "off", "old", "ready", "stranger"])
        XCTAssertEqual(mixed.map(\.availability),
                       [.away, .switchedOff, .needsUpdating, .eligible, .notAccepted])
        XCTAssertEqual(mixed.filter(\.isEligible).map(\.name), ["ready"])
    }

    func testThePrimaryAndWorkMacsAreNeverListed() {
        let listed = list(
            [entry("studio", primary: true), entry("anvil", egress: .work), entry("anvil2", egress: .work),
             entry("liar"), entry("quiet"), entry("mac-b")],
            cards: [card("studio"), card("anvil"), card("liar", .notPersonal, supported: false),
                    card("quiet", .open, supported: false), card("mac-b")],
            accepted: ["studio", "anvil", "anvil2", "liar", "quiet", "mac-b"])

        XCTAssertEqual(listed.map(\.name), ["mac-b"])
    }

    func testAwayOutranksEveryOtherReason() {
        let listed = list([entry("a", connected: false), entry("b", connected: false)],
                          cards: [card("b", .switchedOff)])

        XCTAssertEqual(listed.map(\.availability), [.away, .away])
    }

    func testAMacWithNoCardNeedsUpdatingEvenIfItHasNotAcceptedThisDevice() {
        XCTAssertEqual(list([entry("old")]).map(\.availability), [.needsUpdating])
    }

    func testASwitchedOffMacSaysSoBeforeSayingItHasNotAcceptedThisDevice() {
        XCTAssertEqual(list([entry("off")], cards: [card("off", .switchedOff)]).map(\.availability), [.switchedOff])
    }

    func testOnlyAnUnusableMacHasAReasonAndEachReasonIsItsOwn() {
        var reasons: [String] = []
        for host in mixed {
            let reason = host.reason(device: "Ada's iPhone")
            if host.isEligible {
                XCTAssertNil(reason, host.name)
            } else {
                XCTAssertFalse((reason ?? "").isEmpty, host.name)
                reasons.append(reason ?? "")
            }
        }
        XCTAssertEqual(Set(reasons).count, 4, "\(reasons)")
    }

    func testOneEligibleMacAndNoOthersNeedsNoHostRow() {
        let one = list([entry("studio", primary: true), entry("mac-b"), entry("anvil", egress: .work)],
                       cards: [card("mac-b")], accepted: ["mac-b"])

        XCTAssertFalse(NewSessionHosts.showsHostRow(one))
    }

    func testAnotherMacEvenAnUnusableOneShowsTheHostRow() {
        let two = list([entry("mac-b"), entry("air")], cards: [card("mac-b"), card("air")],
                       accepted: ["mac-b", "air"])
        XCTAssertTrue(NewSessionHosts.showsHostRow(two))

        let oneAway = list([entry("mac-b"), entry("air", connected: false)], cards: [card("mac-b")],
                           accepted: ["mac-b"])
        XCTAssertTrue(NewSessionHosts.showsHostRow(oneAway))
    }

    func testAnOnlyMacThatCannotBeUsedStillShowsTheHostRowSoItsReasonIsSeen() {
        XCTAssertTrue(NewSessionHosts.showsHostRow(list([entry("mac-b")], cards: [card("mac-b", .switchedOff)])))
    }

    func testTheInitialMacIsTheLastUsedIfEligibleElseTheFirstEligibleElseNone() {
        let macs = list([entry("air"), entry("mac-b"), entry("zed", connected: false)],
                        cards: [card("air"), card("mac-b")], accepted: ["air", "mac-b"])

        XCTAssertEqual(NewSessionHosts.initialHost(macs, last: "mac-b"), "mac-b")
        XCTAssertEqual(NewSessionHosts.initialHost(macs, last: nil), "air")
        XCTAssertEqual(NewSessionHosts.initialHost(macs, last: "zed"), "air", "the last one used is away")
        XCTAssertEqual(NewSessionHosts.initialHost(macs, last: "forgotten"), "air")
        XCTAssertNil(NewSessionHosts.initialHost(list([entry("mac-b")]), last: "mac-b"))
    }
}

final class NewSessionFormTests: XCTestCase {

    private static let allLevels = ["low", "medium", "high", "xhigh", "max"]

    private var sonnet: ModelFamilyWire {
        ModelFamilyWire(alias: "sonnet", displayName: "Sonnet", resolved: nil,
                        efforts: ["low", "high"], rank: 2)
    }

    private var opus: ModelFamilyWire {
        ModelFamilyWire(alias: "opus", displayName: "Opus", resolved: nil, efforts: Self.allLevels, rank: 3)
    }

    private var cody: NewSessionAgentWire { NewSessionAgentWire(name: "cody", model: "sonnet", effort: "high") }
    private var claudia: NewSessionAgentWire { NewSessionAgentWire(name: "claudia", model: "opus") }
    private var annie: NewSessionAgentWire { NewSessionAgentWire(name: "annie") }

    private func options(agents: [NewSessionAgentWire]? = nil, defaultAgent: String? = "cody",
                         models: [ModelFamilyWire]? = nil, projects: [String] = ["blog", "notes-app"],
                         truncated: Bool = false) -> NewSessionOptionsWire {
        NewSessionOptionsWire(host: "mac-b", requestId: "r1", gate: .open,
                              agents: agents ?? [annie, claudia, cody], defaultAgent: defaultAgent,
                              models: models ?? [sonnet, opus], projects: projects, truncated: truncated)
    }

    private func loaded(_ o: NewSessionOptionsWire? = nil) -> NewSessionForm {
        var form = NewSessionForm()
        form.load(o ?? options())
        return form
    }

    // MARK: - Before and at load

    func testAnEmptyFormIsNotLoadedAndAsksForNothing() {
        let form = NewSessionForm()

        XCTAssertFalse(form.isLoaded)
        XCTAssertNil(form.request)
        XCTAssertEqual(form.placeholder, "")
    }

    func testTheFormOffersExactlyWhatTheDaemonSent() {
        let form = loaded(options(truncated: true))

        XCTAssertTrue(form.isLoaded)
        XCTAssertEqual(form.agents, [annie, claudia, cody])
        XCTAssertEqual(form.projects, ["blog", "notes-app"])
        XCTAssertEqual(form.projectChoices, [nil, "blog", "notes-app"])
        XCTAssertEqual(NewSessionForm.noCodebaseTitle, "No codebase")
        XCTAssertEqual(form.pickers.modelRows.map(\.value), [nil, "sonnet", "opus"])
        XCTAssertTrue(form.truncated)
    }

    func testTheFormStartsOnTheDaemonsDefaultAgentAndTheFirstProject() {
        let form = loaded()

        XCTAssertEqual(form.agent, "cody")
        XCTAssertEqual(form.project, "blog")
        XCTAssertEqual(form.pickers.selectedModel, "sonnet")
        XCTAssertEqual(form.pickers.selectedEffort, "high")
    }

    func testWithNoDefaultAgentItStartsOnClaudiaElseTheFirst() {
        XCTAssertEqual(loaded(options(defaultAgent: nil)).agent, "claudia")
        XCTAssertEqual(loaded(options(agents: [annie, cody], defaultAgent: nil)).agent, "annie")
    }

    func testWithNoProjectsItStartsWithNoCodebase() {
        let form = loaded(options(projects: []))

        XCTAssertNil(form.project)
        XCTAssertEqual(form.projectChoices, [nil])
    }

    // MARK: - What is asked for

    func testAnUntouchedFormAsksForNoModelNoEffortAndNoLabel() {
        XCTAssertEqual(loaded().request,
                       NewSessionRequest(agent: "cody", project: "blog", model: nil, effort: nil, label: nil))
    }

    func testThePicksAreWhatIsAskedFor() {
        var form = loaded()
        form.pickAgent("claudia")
        form.pickProject("notes-app")
        form.pickModel("opus")
        form.pickEffort("max")
        form.label = "  Fix login  "

        XCTAssertEqual(form.request, NewSessionRequest(agent: "claudia", project: "notes-app", model: "opus",
                                                       effort: "max", label: "Fix login"))
    }

    func testNoCodebaseIsAskedForAsNoProject() {
        var form = loaded()
        form.pickProject(nil)

        XCTAssertNil(form.project)
        XCTAssertEqual(form.request?.agent, "cody")
        XCTAssertNil(form.request?.project)
    }

    func testABlankLabelIsAskedForAsNone() {
        var form = loaded()
        form.label = "   "

        XCTAssertNil(form.request?.label)
    }

    func testTheModelFollowsTheAgentUntilPicked() {
        var form = loaded()
        form.pickAgent("claudia")
        XCTAssertEqual(form.pickers.selectedModel, "opus")
        XCTAssertNil(form.pickers.selectedEffort)

        form.pickModel("sonnet")
        form.pickAgent("cody")
        form.pickAgent("claudia")

        XCTAssertEqual(form.pickers.selectedModel, "sonnet")
    }

    // MARK: - The name

    func testThePlaceholderIsTheNameTheSessionWouldGetAndALabelReplacesIt() {
        var form = loaded()
        XCTAssertEqual(form.placeholder, "Cody in Blog")
        XCTAssertEqual(form.displayName, "Cody in Blog")

        form.pickProject(nil)
        XCTAssertEqual(form.placeholder, "Cody (no codebase)")
        form.pickProject("notes-app")
        form.pickAgent("claudia")
        XCTAssertEqual(form.placeholder, "Claudia in Notes App")

        form.label = "Fix login"
        XCTAssertEqual(form.displayName, "Fix login")
        XCTAssertEqual(form.placeholder, "Claudia in Notes App")
    }

    // MARK: - Load, reload, clear

    func testAFreshLoadKeepsOnlyTheLabel() {
        var form = loaded()
        form.label = "Fix login"
        form.pickAgent("claudia")
        form.pickModel("sonnet")

        form.load(options())

        XCTAssertEqual(form.label, "Fix login")
        XCTAssertEqual(form.agent, "cody")
        XCTAssertFalse(form.pickers.userTouchedModel)
    }

    func testAReloadKeepsEveryChoiceThatIsStillOffered() {
        var form = loaded()
        form.label = "Fix login"
        form.pickAgent("claudia")
        form.pickProject("notes-app")
        form.pickModel("sonnet")
        form.pickEffort("low")
        let before = form.request

        form.reload(options(projects: ["another", "blog", "notes-app"]))

        XCTAssertEqual(form.request, before)
        XCTAssertTrue(form.wentAway.isEmpty)
        XCTAssertEqual(form.projects, ["another", "blog", "notes-app"])
    }

    func testAReloadKeepsAChoiceOfNoCodebase() {
        var form = loaded()
        form.pickProject(nil)

        form.reload(options())

        XCTAssertNil(form.project)
        XCTAssertTrue(form.wentAway.isEmpty)
    }

    func testAReloadResetsAnAgentAndProjectThatWentAwayAndMarksThem() {
        var form = loaded()
        form.label = "Fix login"
        form.pickAgent("claudia")
        form.pickProject("notes-app")

        form.reload(options(agents: [annie, cody], projects: ["blog"]))

        XCTAssertEqual(form.agent, "cody")
        XCTAssertEqual(form.project, "blog")
        XCTAssertEqual(form.wentAway, [.agent, .project])
        XCTAssertEqual(form.label, "Fix login")
    }

    func testAReloadDropsAPickedModelThatWentAwayAndMarksIt() {
        var form = loaded()
        form.pickModel("opus")

        form.reload(options(models: [sonnet]))

        XCTAssertNil(form.request?.model)
        XCTAssertTrue(form.wentAway.contains(.model), "\(form.wentAway)")
    }

    func testAReloadDropsAPickedEffortTheModelNoLongerOffersAndMarksIt() {
        var form = loaded()
        form.pickEffort("low")
        let lessSonnet = ModelFamilyWire(alias: "sonnet", displayName: "Sonnet", resolved: nil,
                                         efforts: ["high"], rank: 2)

        form.reload(options(models: [lessSonnet, opus]))

        XCTAssertNil(form.request?.effort)
        XCTAssertEqual(form.wentAway, [.effort])
    }

    func testPickingAFieldClearsItsWentAwayMarkOnly() {
        var form = loaded()
        form.pickAgent("claudia")
        form.pickProject("notes-app")
        form.reload(options(agents: [annie, cody], projects: ["blog"]))

        form.pickAgent("annie")
        XCTAssertEqual(form.wentAway, [.project])

        form.pickProject(nil)
        XCTAssertTrue(form.wentAway.isEmpty)
    }

    func testClearingTheChoicesForAnotherMacKeepsOnlyTheLabel() {
        var form = loaded(options(truncated: true))
        form.label = "Fix login"
        form.pickModel("opus")

        form.clearChoices()

        XCTAssertEqual(form.label, "Fix login")
        XCTAssertFalse(form.isLoaded)
        XCTAssertEqual(form.agents, [])
        XCTAssertEqual(form.projects, [])
        XCTAssertNil(form.agent)
        XCTAssertNil(form.project)
        XCTAssertNil(form.pickers.selectedModel)
        XCTAssertFalse(form.pickers.userTouchedModel)
        XCTAssertTrue(form.wentAway.isEmpty)
        XCTAssertFalse(form.truncated)
        XCTAssertNil(form.request)
    }
}
