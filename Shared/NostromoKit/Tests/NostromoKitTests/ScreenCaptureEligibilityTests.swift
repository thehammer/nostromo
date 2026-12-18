// NostromoKit — ScreenCaptureEligibilityTests.swift
//
// When the app may take its own screen into a picture (phone-send-screen, part 3). A work Mac's
// content and Fred's and Teri's tabs never leave the phone in a picture, so the one rule says no
// unless EVERY condition holds; each is tested alone against an otherwise allowed screen.

import XCTest
@testable import NostromoKit

final class ScreenCaptureEligibilityTests: XCTestCase {

    private let egress: [String: HostEgress] = ["Sendai": .personal, "studio": .personal, "tokyo": .personal,
                                                "kobe": .work]
    private let allPersonal: [String: HostEgress] = ["Sendai": .personal, "studio": .personal]

    private func allows(_ screen: VisibleScreen, egress table: [String: HostEgress]? = nil,
                        act: Bool = true, setting: Bool = true, promptUp: Bool = false) -> Bool {
        ScreenCaptureEligibility.allows(screen: screen, hostEgress: table ?? egress, actAvailable: act,
                                        setting: setting, promptUp: promptUp)
    }

    func testAPersonalChatWithEverythingInOrderIsAllowed() {
        XCTAssertTrue(allows(.chat(host: "studio")))
    }

    func testTheSettingBeingOffAloneForbidsIt() {
        XCTAssertFalse(allows(.chat(host: "studio"), setting: false))
    }

    func testActNotBeingAvailableAloneForbidsIt() {
        XCTAssertFalse(allows(.chat(host: "studio"), act: false))
    }

    func testAPromptBeingUpAloneForbidsIt() {
        XCTAssertFalse(allows(.chat(host: "studio"), promptUp: true))
    }

    func testAListWithOneWorkHostAmongPersonalOnesIsForbidden() {
        XCTAssertTrue(allows(.list(hosts: ["Sendai", "studio", "tokyo"])))
        XCTAssertFalse(allows(.list(hosts: ["Sendai", "studio", "kobe"])))
    }

    func testAHostWhoseEgressIsUnknownIsTreatedAsWork() {
        XCTAssertFalse(allows(.chat(host: "ghost")))
        XCTAssertFalse(allows(.list(hosts: ["studio", "ghost"])))
    }

    func testAChatOnAWorkHostIsForbidden() {
        XCTAssertFalse(allows(.chat(host: "kobe")))
    }

    func testFredsAndTerisTabsAreForbiddenEvenWithEveryHostPersonal() {
        XCTAssertFalse(allows(.primaryTab(.fred), egress: allPersonal))
        XCTAssertFalse(allows(.primaryTab(.teri), egress: allPersonal))
    }

    func testPerrisTabSettingsAndOtherScreensAreAllowed() {
        XCTAssertTrue(allows(.primaryTab(.perri)))
        XCTAssertTrue(allows(.settings))
        XCTAssertTrue(allows(.other))
    }

    func testPerrisTabAndSettingsStillNeedTheOtherConditions() {
        for screen in [VisibleScreen.primaryTab(.perri), .settings, .other] {
            XCTAssertFalse(allows(screen, setting: false))
            XCTAssertFalse(allows(screen, act: false))
            XCTAssertFalse(allows(screen, promptUp: true))
        }
    }

    // MARK: - Several screens at once

    private func allowsAll(_ screens: [VisibleScreen], promptUp: Bool = false) -> Bool {
        ScreenCaptureEligibility.allows(screens: screens, hostEgress: egress, actAvailable: true,
                                        setting: true, promptUp: promptUp)
    }

    func testEveryScreenShownMustAllowIt() {
        XCTAssertTrue(allowsAll([.list(hosts: ["studio"]), .settings]))
        XCTAssertFalse(allowsAll([.list(hosts: ["studio"]), .chat(host: "kobe")]))
        XCTAssertFalse(allowsAll([.settings, .primaryTab(.fred)]))
    }

    func testNoScreenReportedMeansNo() {
        XCTAssertFalse(allowsAll([]))
    }

    func testAPromptUpForbidsAnyCombination() {
        XCTAssertFalse(allowsAll([.settings], promptUp: true))
    }

    // MARK: - Is a prompt up (the six facts)

    private func promptUp(unlocking: Bool = false, faceIDPromptUp: Bool = false, grantOffered: Bool = false,
                          pairingConfirmation: Bool = false, decisionSheet: Bool = false,
                          pushItemTapped: Bool = false) -> Bool {
        ScreenCaptureEligibility.promptUp(unlocking: unlocking, faceIDPromptUp: faceIDPromptUp,
                                          grantOffered: grantOffered, pairingConfirmation: pairingConfirmation,
                                          decisionSheet: decisionSheet, pushItemTapped: pushItemTapped)
    }

    func testNoPromptIsUpWhenNoneOfTheSixFactsHolds() {
        XCTAssertFalse(promptUp())
    }

    func testAnApprovalDecisionSheetAloneIsAPrompt() {
        XCTAssertTrue(promptUp(decisionSheet: true))
    }

    func testTheDenySheetAloneIsAPromptBecauseItShowsApprovalCommands() {
        XCTAssertTrue(ScreenCaptureEligibility.promptUp(unlocking: false, faceIDPromptUp: false, grantOffered: false,
                                                        pairingConfirmation: false, decisionSheet: false,
                                                        pushItemTapped: false, denySheet: true))
    }

    func testATappedPushItemAloneIsAPrompt() {
        XCTAssertTrue(promptUp(pushItemTapped: true))
    }

    func testAPairingConfirmationAloneIsAPrompt() {
        XCTAssertTrue(promptUp(pairingConfirmation: true))
    }

    func testAnActGrantBeingOfferedAloneIsAPrompt() {
        XCTAssertTrue(promptUp(grantOffered: true))
    }

    func testAnActUnlockInProgressAloneIsAPrompt() {
        XCTAssertTrue(promptUp(unlocking: true))
    }

    func testAFaceIDPromptAloneIsAPrompt() {
        XCTAssertTrue(promptUp(faceIDPromptUp: true))
    }

    func testAPromptIsUpExactlyWhenAnyOfTheSixFactsHolds() {
        for row in 0 ..< 64 {
            let bits = (0 ..< 6).map { row & (1 << $0) != 0 }
            let expected = bits.contains(true)
            let actual = promptUp(unlocking: bits[0], faceIDPromptUp: bits[1], grantOffered: bits[2],
                                  pairingConfirmation: bits[3], decisionSheet: bits[4], pushItemTapped: bits[5])
            XCTAssertEqual(actual, expected, "facts \(bits)")
        }
    }

    // MARK: - Which window answers a screenshot

    func testOnlyTheKeyWindowOfASceneInFrontMayOffer() {
        XCTAssertTrue(ScreenCaptureEligibility.windowMayOffer(sceneInFront: true, isKeyWindow: true))
        XCTAssertFalse(ScreenCaptureEligibility.windowMayOffer(sceneInFront: true, isKeyWindow: false),
                       "a window that is not the key window stays quiet")
        XCTAssertFalse(ScreenCaptureEligibility.windowMayOffer(sceneInFront: false, isKeyWindow: true),
                       "a scene that is not in front stays quiet")
        XCTAssertFalse(ScreenCaptureEligibility.windowMayOffer(sceneInFront: false, isKeyWindow: false))
    }
    // Needs a device: whether the system reports exactly ONE key window across two side-by-side iPad
    // windows (so one screenshot raises one offer, not two). This rule only says what each window does with
    // the answer it is given.

    // MARK: - Is Act available at all

    func testActIsAvailableOnlyWhenAllThreeHold() {
        XCTAssertTrue(ScreenCaptureEligibility.actAvailable(canAct: true, primaryServesImages: true,
                                                            personalHostKnown: true))
        XCTAssertFalse(ScreenCaptureEligibility.actAvailable(canAct: false, primaryServesImages: true,
                                                             personalHostKnown: true))
        XCTAssertFalse(ScreenCaptureEligibility.actAvailable(canAct: true, primaryServesImages: false,
                                                             personalHostKnown: true))
        XCTAssertFalse(ScreenCaptureEligibility.actAvailable(canAct: true, primaryServesImages: true,
                                                             personalHostKnown: false))
    }

    // MARK: - Perri's tab

    func testPerrisQueueOfThePrimaryAloneIsThePrimaryTab() {
        XCTAssertEqual(VisibleScreen.perri(satellites: [], primaryHasContent: true), .primaryTab(.perri))
        XCTAssertEqual(VisibleScreen.perri(satellites: [], primaryHasContent: false), .primaryTab(.perri))
    }

    func testPerrisQueueShowingASatellitesRowsIsAListOfThoseHosts() {
        XCTAssertEqual(VisibleScreen.perri(satellites: ["studio"], primaryHasContent: false),
                       .list(hosts: ["studio"], includesPrimary: false))
        XCTAssertEqual(VisibleScreen.perri(satellites: ["studio", "kobe"], primaryHasContent: true),
                       .list(hosts: ["studio", "kobe"], includesPrimary: true))
        XCTAssertFalse(allows(.perri(satellites: ["tokyo", "kobe"], primaryHasContent: true)),
                       "a work Mac's rows on screen forbid it")
    }

    // MARK: - The primary is a host by identity

    func testThePrimaryIsPersonalEvenWhenNoHostEgressIsKnown() {
        XCTAssertTrue(allows(.list(hosts: [], includesPrimary: true), egress: [:]))
        XCTAssertFalse(allows(.list(hosts: ["studio"], includesPrimary: true), egress: [:]),
                       "a satellite still has to be known personal")
        XCTAssertTrue(allows(.list(hosts: ["studio"], includesPrimary: true), egress: ["studio": .personal]))
        XCTAssertFalse(allows(.list(hosts: ["kobe"], includesPrimary: true)), "a work satellite beside it forbids")
    }

    func testAListShowingNoRowsOfAnyHostIsNotMadeForbiddenByTheEmptyEgressTable() {
        XCTAssertTrue(allows(.list(hosts: [], includesPrimary: false), egress: [:]))
    }

    func testASatelliteNamedLikeThePrimaryIsNotTheTrustedPrimary() {
        XCTAssertFalse(allows(.list(hosts: ["This Mac"]), egress: [:]),
                       "only the primary flag, never a name, is the primary")
    }
}
