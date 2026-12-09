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
        XCTAssertEqual(VisibleScreen.perri(shownHosts: ["Sendai"], primary: "Sendai"), .primaryTab(.perri))
    }

    func testPerrisQueueShowingASatellitesRowsIsAListOfThoseHosts() {
        XCTAssertEqual(VisibleScreen.perri(shownHosts: ["studio"], primary: "Sendai"), .list(hosts: ["studio"]))
        guard case .list(let hosts) = VisibleScreen.perri(shownHosts: ["Sendai", "kobe"], primary: "Sendai") else {
            return XCTFail("a satellite's rows make it a list")
        }
        XCTAssertTrue(hosts.contains("kobe"))
        XCTAssertFalse(allows(.perri(shownHosts: ["Sendai", "kobe"], primary: "Sendai")),
                       "a work Mac's rows on screen forbid it")
    }
}
