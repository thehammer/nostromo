// NostromoKit — ModelPickerRulesTests.swift
//
// The agent / model / effort rules of the Mac's New Session dialog, now one shared implementation that the
// phone's form uses too, plus the naming rules both use. What these guard:
//   * untouched pickers follow the agent; a person's pick stays;
//   * an effort the model does not offer is dropped, and an effort needs a model;
//   * the Mac sends what its pickers show once either was touched; a device sends only what was picked,
//     so what was left alone goes as absent;
//   * a label and a default name come out as the Mac writes them.

import XCTest
@testable import NostromoKit

final class ModelPickerRulesTests: XCTestCase {

    private typealias Rules = ModelPickerRules

    private static let allLevels = ["low", "medium", "high", "xhigh", "max"]

    private func family(_ alias: String, _ display: String, rank: Int, efforts: [String]) -> ModelFamilyWire {
        ModelFamilyWire(alias: alias, displayName: display, resolved: nil, efforts: efforts, rank: rank)
    }

    /// Haiku takes no effort; Sonnet low..high; Opus everything. Given out of rank order on purpose.
    private var families: [ModelFamilyWire] {
        [family("opus", "Opus", rank: 3, efforts: Self.allLevels),
         family("haiku", "Haiku", rank: 1, efforts: []),
         family("sonnet", "Sonnet", rank: 2, efforts: ["low", "medium", "high"])]
    }

    private var newer: [ModelFamilyWire] {
        [family("claude-sonnet-5-6", "Sonnet 5.6", rank: 2, efforts: ["low", "xhigh"])]
    }

    private var catalog: Rules.Catalog { Rules.Catalog(families: families) }

    private func makeRules(startModel: String? = nil, startEffort: String? = nil,
                       catalog: Rules.Catalog? = nil) -> Rules {
        var rules = Rules()
        rules.update(catalog: catalog ?? self.catalog, startModel: startModel, startEffort: startEffort)
        return rules
    }

    private func enabledEfforts(_ rules: Rules) -> [String?] {
        rules.effortRows.filter(\.isEnabled).map(\.value)
    }

    // MARK: - Start, follow, stick

    func testUntouchedPickersShowTheAgentsStartModelAndEffort() {
        let rules = makeRules(startModel: "opus", startEffort: "high")

        XCTAssertEqual(rules.selectedModel, "opus")
        XCTAssertEqual(rules.selectedEffort, "high")
        XCTAssertFalse(rules.userTouchedModel)
        XCTAssertFalse(rules.userTouchedEffort)
    }

    func testAnAgentWithNoStartShowsDefaultForBoth() {
        let rules = makeRules()

        XCTAssertNil(rules.selectedModel)
        XCTAssertNil(rules.selectedEffort)
    }

    func testUntouchedPickersFollowAChangeOfAgent() {
        var rules = makeRules(startModel: "opus", startEffort: "high")

        rules.update(catalog: catalog, startModel: "sonnet", startEffort: nil)

        XCTAssertEqual(rules.selectedModel, "sonnet")
        XCTAssertNil(rules.selectedEffort)
    }

    func testAPickedModelStaysWhenTheAgentChanges() {
        var rules = makeRules(startModel: "opus", startEffort: "high")
        rules.pickModel("haiku")

        rules.update(catalog: catalog, startModel: "sonnet", startEffort: nil)

        XCTAssertEqual(rules.selectedModel, "haiku")
    }

    func testAPickedEffortStaysWhileTheModelStillFollowsTheAgent() {
        var rules = makeRules(startModel: "sonnet")
        rules.pickEffort("low")

        rules.update(catalog: catalog, startModel: "opus", startEffort: "high")

        XCTAssertEqual(rules.selectedModel, "opus")
        XCTAssertEqual(rules.selectedEffort, "low")
    }

    // MARK: - Effort follows the model

    func testAnEffortTheNewModelDoesNotOfferFallsBackToDefault() {
        var rules = makeRules(startModel: "opus", startEffort: "high")
        rules.pickEffort("max")

        rules.pickModel("sonnet")

        XCTAssertNil(rules.selectedEffort)
    }

    func testAKnownModelOffersOnlyItsOwnLevelsAndDefault() {
        XCTAssertEqual(enabledEfforts(makeRules(startModel: "sonnet")), [nil, "low", "medium", "high"])
        XCTAssertEqual(enabledEfforts(makeRules(startModel: "haiku")), [nil], "Haiku takes no effort")
    }

    func testTheEffortRowsAreDefaultThenEveryLevel() {
        let rows = makeRules(startModel: "sonnet").effortRows

        XCTAssertEqual(rows.map(\.value), [nil, "low", "medium", "high", "xhigh", "max"])
        XCTAssertEqual(rows.map(\.title), ["Default", "low", "medium", "high", "xhigh", "max"])
    }

    func testAStartModelTheCatalogueDoesNotKnowOffersEveryLevel() {
        let rules = makeRules(startModel: "claude-mystery-1")

        XCTAssertNil(rules.selectedModel, "no row of its own: Default, which means the agent's model")
        XCTAssertTrue(rules.isEffortEnabled)
        XCTAssertEqual(enabledEfforts(rules), [nil, "low", "medium", "high", "xhigh", "max"])
    }

    func testWithNoModelResolvedEffortIsOffAndCannotBePicked() {
        var rules = makeRules()
        XCTAssertFalse(rules.isEffortEnabled)

        rules.pickEffort("high")

        XCTAssertNil(rules.selectedEffort)
        XCTAssertFalse(rules.userTouchedEffort)
        XCTAssertNil(rules.choice)
    }

    func testPickingAModelTurnsEffortOnAndGoingBackDropsIt() {
        var rules = makeRules()
        rules.pickModel("opus")
        XCTAssertTrue(rules.isEffortEnabled)
        rules.pickEffort("high")

        rules.pickModel(nil)

        XCTAssertFalse(rules.isEffortEnabled)
        XCTAssertNil(rules.selectedEffort, "a stale effort would have no model to go with")
    }

    // MARK: - The model rows

    func testModelRowsAreDefaultThenFamiliesCheapestFirstWithNewerVersionsUnderTheirFamily() {
        let rules = makeRules(catalog: Rules.Catalog(families: families, newer: newer))

        XCTAssertEqual(rules.modelRows.map(\.value), [nil, "haiku", "sonnet", "claude-sonnet-5-6", "opus"])
        XCTAssertEqual(rules.modelRows.map(\.title),
                       ["CLI default", "Haiku", "Sonnet", "Sonnet 5.6 \u{2014} newer than the default", "Opus"])
    }

    func testAFlatCatalogueFromADeviceReadSortsFullNamesIntoNewerVersions() {
        let flat = Rules.Catalog(flat: families + newer)

        let rows = makeRules(catalog: flat).modelRows

        XCTAssertEqual(rows.map(\.value), [nil, "haiku", "sonnet", "claude-sonnet-5-6", "opus"])
    }

    func testTheDefaultRowSaysWhatDefaultMeansForTheAgent() {
        XCTAssertEqual(makeRules(startModel: "sonnet").modelRows.first?.title, "Agent default (Sonnet)")
        XCTAssertEqual(makeRules(startModel: "claude-sonnet-5-6",
                             catalog: Rules.Catalog(families: families, newer: newer)).modelRows.first?.title,
                       "Agent default (Sonnet 5.6)")
        XCTAssertEqual(makeRules().modelRows.first?.title, "CLI default")
    }

    func testAStartOnAPinnedNameWithNoRowSelectsItsFamily() {
        XCTAssertEqual(makeRules(startModel: "claude-sonnet-4-1").selectedModel, "sonnet")
    }

    func testOnceTheAliasMovesUpAPickedVersionBecomesTheFamilyRow() {
        var rules = makeRules(catalog: Rules.Catalog(families: families, newer: newer))
        rules.pickModel("claude-sonnet-5-6")

        rules.update(catalog: catalog, startModel: nil, startEffort: nil)

        XCTAssertEqual(rules.selectedModel, "sonnet")
    }

    // MARK: - The Mac's choice

    func testTheMacSendsNothingForAnUntouchedPair() {
        XCTAssertNil(makeRules(startModel: "opus", startEffort: "high").choice)
    }

    func testTheMacSendsWhatThePickersShowOnceEitherWasTouched() {
        var effortOnly = makeRules(startModel: "sonnet")
        effortOnly.pickEffort("low")
        XCTAssertEqual(effortOnly.choice, Rules.Choice(model: "sonnet", effort: "low"))

        var modelOnly = makeRules(startModel: "opus", startEffort: "high")
        modelOnly.pickModel("sonnet")
        XCTAssertEqual(modelOnly.choice, Rules.Choice(model: "sonnet", effort: "high"))
    }

    func testTheMacSendsTheAgentsModelWhenDefaultIsPickedAgain() {
        var rules = makeRules(startModel: "sonnet")
        rules.pickModel("opus")
        rules.pickEffort("high")
        rules.pickModel(nil)

        XCTAssertEqual(rules.choice, Rules.Choice(model: "sonnet", effort: "high"))
    }

    // MARK: - A device's choice

    func testADeviceSendsNeitherWhenNeitherWasTouched() {
        XCTAssertEqual(makeRules(startModel: "opus", startEffort: "high").deviceChoice,
                       Rules.Choice(model: nil, effort: nil))
    }

    func testADeviceSendsAnEffortAloneWithNoModel() {
        var rules = makeRules(startModel: "sonnet")
        rules.pickEffort("low")

        XCTAssertEqual(rules.deviceChoice, Rules.Choice(model: nil, effort: "low"))
    }

    func testADeviceSendsAPickedModelWithTheEffortItShows() {
        var rules = makeRules(startModel: "opus", startEffort: "high")
        rules.pickModel("sonnet")

        XCTAssertEqual(rules.deviceChoice, Rules.Choice(model: "sonnet", effort: "high"))
    }

    func testADeviceThatPickedDefaultAgainSendsNoModel() {
        var rules = makeRules(startModel: "sonnet")
        rules.pickModel("opus")
        rules.pickEffort("high")
        rules.pickModel(nil)

        XCTAssertEqual(rules.deviceChoice, Rules.Choice(model: nil, effort: "high"))
    }

    // MARK: - Naming

    func testModelNamingNamesTheFamilyAndFindsItsNewerVersions() {
        XCTAssertEqual(ModelNaming.effortLevels, Self.allLevels)
        XCTAssertEqual(ModelNaming.newerHint, "newer than the default")
        XCTAssertEqual(ModelNaming.familyName(forModel: "opus"), "Opus")
        XCTAssertEqual(ModelNaming.familyName(forModel: "claude-sonnet-5-6"), "Sonnet")
        XCTAssertEqual(ModelNaming.familyName(forModel: "claude-3-5-sonnet"), "Sonnet")
        XCTAssertEqual(ModelNaming.newerVersions(of: "sonnet", in: newer), newer)
        XCTAssertEqual(ModelNaming.newerVersions(of: "opus", in: newer), [])
    }

    func testTheDefaultNameOfASessionIsTheMacsOwn() {
        XCTAssertEqual(FocusNaming.defaultName(agent: "cody", project: "admin-portal"), "Cody in Admin Portal")
        XCTAssertEqual(FocusNaming.defaultName(agent: "claudia", project: "blog"), "Claudia in Blog")
        XCTAssertEqual(FocusNaming.defaultName(agent: "cody", project: nil), "Cody (no codebase)")
    }

    func testALabelIsCleanedTrimmedCappedAtSixtyAndBlankIsNone() {
        XCTAssertEqual(FocusNaming.maxLabelLength, 60)
        XCTAssertNil(FocusNaming.normalizedLabel(nil))
        XCTAssertNil(FocusNaming.normalizedLabel(" \n\t "))
        XCTAssertNil(FocusNaming.normalizedLabel("\u{200B}\u{202E}"))
        XCTAssertEqual(FocusNaming.normalizedLabel("  Login  Flow "), "Login  Flow")
        XCTAssertEqual(FocusNaming.normalizedLabel("Fix\nlogin\tnow"), "Fix login now")
        XCTAssertEqual(FocusNaming.normalizedLabel("Fi\u{7}x\u{202E}\u{200B}\u{FEFF}!"), "Fix!")
        XCTAssertEqual(FocusNaming.normalizedLabel(String(repeating: "a", count: 61)),
                       String(repeating: "a", count: 60))
        XCTAssertEqual(FocusNaming.normalizedLabel("   " + String(repeating: "a", count: 59) + " bcd"),
                       String(repeating: "a", count: 59), "leading space is not counted, a cut leaves no tail")
    }
}
