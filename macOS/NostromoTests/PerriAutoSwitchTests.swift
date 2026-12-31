import XCTest
import AppKit
import struct NostromoKit.PerriAutoRules
import enum NostromoKit.PerriAutoScopeDigest

// Perri's auto mode, the Mac's controls: the store, the row at the top of the Perri pane, the sheet that turns it
// on and the block in Settings ▸ Devices.
//
//   1. It shows what the daemon last said and never its own click.
//   2. Turning it on and keeping it on loosen what Nostromo may do as the operator (it posts reviews to GitHub
//      with nobody answering), so both are person-only: a synthetic or app-control event, a stale event and an
//      Accessibility press with VoiceOver off send nothing. Turning it on also goes through a sheet whose button
//      acts only on a single press made `PersonGate.armDelay` after it appeared.
//   3. What is agreed to is what was drawn: the digest sent is the one of the rules version on screen, and if the
//      daemon's has moved on, nothing is sent.
//   4. Turning it off needs nothing: no gesture, no confirmation.
//
// Harness notes. The store talks to a recording fake transport; frames are the daemon's goldens
// (`PerriAutoGoldens`). A person is `DSS.humanClick`, an Accessibility press is `accessibilityPerformPress()`
// after a person's click was made genuinely current, and the gate reads a clock turned by hand (`DSSClock`).
// The row's `present` does not begin a real sheet: it only puts the sheet's window off screen, so events can
// resolve to it.

// MARK: - Fake transport and helpers

private final class AutoFakeTransport: PerriAutoTransport {
    struct TurnOn: Equatable {
        let request: String
        let reconfirm: Bool
        let digest: String
    }

    private(set) var gets: [String] = []
    private(set) var turnOns: [TurnOn] = []
    private(set) var turnOffs: [String] = []
    private(set) var logs: [(request: String, limit: Int)] = []
    /// What each verb reports: false pretends nothing was written.
    var accepts = true

    /// Nothing that changes anything was asked of the daemon.
    var changedNothing: Bool { turnOns.isEmpty && turnOffs.isEmpty }
    var sentNothing: Bool { gets.isEmpty && changedNothing && logs.isEmpty }

    func clear() { gets = []; turnOns = []; turnOffs = []; logs = [] }

    func perriAutoGet(requestId: String) -> Bool { gets.append(requestId); return accepts }
    func perriAutoTurnOn(requestId: String, reconfirm: Bool, scopeDigest: String) -> Bool {
        turnOns.append(TurnOn(request: requestId, reconfirm: reconfirm, digest: scopeDigest))
        return accepts
    }
    func perriAutoTurnOff(requestId: String) -> Bool { turnOffs.append(requestId); return accepts }
    func perriAutoLog(requestId: String, limit: Int) -> Bool { logs.append((requestId, limit)); return accepts }
}

private let utc = TimeZone(identifier: "UTC")!
private let testNow = DSS.date(11, 19, 13, 0)
private let v1Digest = PerriAutoScopeDigest.digest(rulesVersion: 1)
private let v2Digest = PerriAutoScopeDigest.digest(rulesVersion: 2)

private let sheetTitle = "Let Perri post her reviews without asking?"
private let fullBody = "While auto mode is on, Nostromo on kobe posts Perri's recommendation to GitHub as you, "
    + "without asking you first, when every rule below holds."
private let shortBody = "Nostromo on kobe posts Perri's recommendation to GitHub as you, without asking you first. "
    + "The rules are in Settings \u{25B8} Devices."
private let workLine = "Your iPhone or iPad can see it and turn it off. Turning it on and keeping it on happen here."
private let rulesChangedLine = "The rules changed: look again"
private let updateLine = "Update Nostromo to turn auto mode on here"
private let needsDaemonLine = "Needs an updated Nostromo daemon"

private func makeStore(_ transport: AutoFakeTransport) -> PerriAutoStore {
    var counter = 0
    return PerriAutoStore(transport: transport, makeId: { counter += 1; return "r\(counter)" })
}

/// A store on a daemon with the feature that has reported the golden `state`; what connecting sent is forgotten.
private func connectedStore(_ transport: AutoFakeTransport, _ state: String,
                            _ mutate: (inout [String: Any]) -> Void = { _ in }) throws -> PerriAutoStore {
    let store = makeStore(transport)
    store.connectionChanged(connected: true, supported: true)
    store.handle(try PerriAutoGoldens.frame(state, mutate))
    transport.clear()
    return store
}

/// Every text on screen below `view` (and `view` itself): labels and button titles of what is not hidden.
private func shownTexts(_ view: NSView) -> [String] {
    guard !view.isHidden else { return [] }
    var out: [String] = []
    if let field = view as? NSTextField { out.append(field.stringValue) }
    if let button = view as? NSButton { out.append(button.title) }
    for sub in view.subviews { out += shownTexts(sub) }
    return out
}

private func shownText(_ view: NSView) -> String { shownTexts(view).joined(separator: "\n") }

private func allButtons(_ view: NSView) -> [NSButton] {
    (view as? NSButton).map { [$0] } ?? view.subviews.flatMap(allButtons)
}

private func offered(_ button: NSButton?) -> Bool {
    guard let button else { return false }
    return !button.isHiddenOrHasHiddenAncestor
}

private func putOffScreen(_ window: NSWindow) {
    window.animationBehavior = .none
    window.setFrameOrigin(NSPoint(x: -30000, y: -30000))
    window.orderFrontRegardless()
}

// MARK: - The store

final class PerriAutoStoreTests: XCTestCase {

    private var transport = AutoFakeTransport()

    override func setUp() {
        super.setUp()
        transport = AutoFakeTransport()
    }

    private func rules(_ version: Int = 1) throws -> PerriAutoRules {
        try XCTUnwrap(PerriAutoRules.rules(for: version))
    }

    // MARK: The connection

    func testConnectingToADaemonWithAutoModeAsksForItOnce() {
        let store = makeStore(transport)
        store.connectionChanged(connected: true, supported: true)
        XCTAssertEqual(transport.gets.count, 1)
        XCTAssertTrue(transport.changedNothing, "asking is not changing")
        XCTAssertTrue(store.supported)
        XCTAssertTrue(store.available)
        XCTAssertNil(store.state, "unknown until the daemon says")
    }

    func testADaemonWithoutAutoModeIsAskedNothing() {
        let store = makeStore(transport)
        store.connectionChanged(connected: true, supported: false)
        XCTAssertTrue(transport.sentNothing)
        XCTAssertFalse(store.supported)
        XCTAssertFalse(store.available)
        XCTAssertFalse(store.offline)
    }

    func testLosingADaemonThatHadAutoModeSaysOfflineAndKeepsItsPlace() {
        let store = makeStore(transport)
        store.connectionChanged(connected: true, supported: true)
        transport.clear()
        store.connectionChanged(connected: false, supported: false)
        XCTAssertTrue(store.offline)
        XCTAssertTrue(store.available)
        XCTAssertTrue(transport.sentNothing)

        store.connectionChanged(connected: true, supported: true)
        XCTAssertFalse(store.offline)
        XCTAssertEqual(transport.gets.count, 1, "a new connection asks again")
    }

    func testADaemonThatNeverHadAutoModeIsNeverShownAsOffline() {
        let store = makeStore(transport)
        store.connectionChanged(connected: false, supported: false)
        XCTAssertFalse(store.offline)
        XCTAssertFalse(store.available)
    }

    // MARK: What the daemon says

    func testTheStateIsWhateverTheDaemonLastSaidReplyOrPush() throws {
        let store = try connectedStore(transport, "off")
        XCTAssertEqual(store.state?.state, .off)
        store.handle(try PerriAutoGoldens.frame("on", requestId: "some-id"))
        XCTAssertEqual(store.state?.state, .on)
        store.handle(try PerriAutoGoldens.frame("tripped_github_refused"))
        XCTAssertEqual(store.state?.state, .tripped)
    }

    func testAFrameWithNoStateKeepsTheStateItHad() throws {
        let store = try connectedStore(transport, "on")
        store.handle(try PerriAutoGoldens.frame("error_not_operator_app", requestId: "x", error: "not_operator_app"))
        XCTAssertEqual(store.state?.state, .on)
    }

    // MARK: Turning it on

    func testTurningItOnForAPersonSendsTheDigestOfTheRulesTheySaw() throws {
        let store = try connectedStore(transport, "off")
        store.turnOn(rules: try rules(), gesture: .click)
        XCTAssertEqual(transport.turnOns.count, 1)
        XCTAssertEqual(transport.turnOns.first?.reconfirm, false)
        XCTAssertEqual(transport.turnOns.first?.digest, v1Digest)
        XCTAssertFalse(transport.turnOns.first?.request.isEmpty ?? true)
        XCTAssertEqual(store.state?.state, .off, "on only when the daemon says so")
    }

    func testWithoutAPersonNothingTurnsItOnOrKeepsItOn() throws {
        let off = try connectedStore(transport, "off")
        off.turnOn(rules: try rules(), gesture: nil)
        XCTAssertTrue(transport.sentNothing)

        let due = try connectedStore(transport, "reconfirm_due")
        due.keepOn(gesture: nil)
        XCTAssertTrue(transport.sentNothing)
    }

    func testRulesTheDaemonNoLongerHasAreNotAgreedTo() throws {
        let store = try connectedStore(transport, "off") { $0["scope_digest"] = v2Digest }
        store.turnOn(rules: try rules(), gesture: .click)
        XCTAssertTrue(transport.changedNothing)
        XCTAssertEqual(store.notice, .rulesChanged)
        XCTAssertEqual(transport.gets.count, 1, "and the state is asked for again")
    }

    func testKeepingItOnSendsAReconfirmWithTheDigestOfThisAppsOwnRules() throws {
        let store = try connectedStore(transport, "reconfirm_due")
        store.keepOn(gesture: .key)
        XCTAssertEqual(transport.turnOns.count, 1)
        XCTAssertEqual(transport.turnOns.first?.reconfirm, true)
        XCTAssertEqual(transport.turnOns.first?.digest, v1Digest)
    }

    func testKeepingItOnUnderRulesThisAppHasNoWordsForSendsNothing() throws {
        let store = try connectedStore(transport, "reconfirm_due") {
            $0["rules_version"] = 2
            $0["scope_digest"] = v2Digest
        }
        store.keepOn(gesture: .click)
        XCTAssertTrue(transport.changedNothing)
        XCTAssertEqual(store.notice, .updateNostromo)
    }

    func testKeepingItOnWhenTheDaemonsDigestIsNotThisAppsSendsNothing() throws {
        let store = try connectedStore(transport, "reconfirm_due") { $0["scope_digest"] = v2Digest }
        store.keepOn(gesture: .click)
        XCTAssertTrue(transport.changedNothing)
        XCTAssertEqual(store.notice, .rulesChanged)
        XCTAssertEqual(transport.gets.count, 1)
    }

    // MARK: Turning it off

    func testTurningItOffNeedsNoPerson() throws {
        for state in ["on", "reconfirm_due"] {
            let fake = AutoFakeTransport()
            let store = try connectedStore(fake, state)
            store.turnOff()
            XCTAssertEqual(fake.turnOffs.count, 1, state)
            XCTAssertTrue(fake.turnOns.isEmpty, state)
        }
    }

    // MARK: What can go wrong

    func testEveryRefusalOfATurnOnIsSaidInItsOwnWords() throws {
        let cases: [(error: String, notice: PerriAutoNotice, words: String)] = [
            ("scope_changed", .rulesChanged, rulesChangedLine),
            ("not_operator_app", .couldNotTurnOn, "Could not turn on: try again"),
            ("save_failed", .couldNotTurnOn, "Could not turn on: try again"),
            ("something_new", .couldNotTurnOn, "Could not turn on: try again"),
            ("unavailable", .unavailable, "Auto mode is not available on this Mac"),
        ]
        for c in cases {
            let fake = AutoFakeTransport()
            let store = try connectedStore(fake, "off")
            store.turnOn(rules: try rules(), gesture: .click)
            let request = try XCTUnwrap(fake.turnOns.first?.request)
            store.handle(try PerriAutoGoldens.frame("off", requestId: request, error: c.error))
            XCTAssertEqual(store.notice, c.notice, c.error)
            XCTAssertEqual(store.notice?.text, c.words, c.error)
        }
    }

    func testAChangedScopeAsksForTheStateAgainAndKeepsSayingSo() throws {
        let store = try connectedStore(transport, "off")
        store.turnOn(rules: try rules(), gesture: .click)
        let request = try XCTUnwrap(transport.turnOns.first?.request)
        store.handle(try PerriAutoGoldens.frame("off", requestId: request, error: "scope_changed"))
        XCTAssertEqual(transport.gets.count, 1)

        store.handle(try PerriAutoGoldens.frame("off", requestId: transport.gets[0]))
        XCTAssertEqual(store.notice, .rulesChanged, "the same state does not erase why nothing happened")
    }

    func testAnOffThatTheDaemonCouldNotSaveSaysSo() throws {
        let store = try connectedStore(transport, "on")
        store.turnOff()
        let request = try XCTUnwrap(transport.turnOffs.first)
        store.handle(try PerriAutoGoldens.frame("on", requestId: request, error: "save_failed"))
        XCTAssertEqual(store.notice, .couldNotTurnOff)
    }

    func testAnErrorForSomeoneElsesRequestIsNotThisStoresFailure() throws {
        let store = try connectedStore(transport, "off")
        store.handle(try PerriAutoGoldens.frame("off", requestId: "not-mine", error: "save_failed"))
        XCTAssertNil(store.notice)
    }

    func testAVerbThatCouldNotBeSentSaysSo() throws {
        let off = try connectedStore(transport, "off")
        transport.accepts = false
        off.turnOn(rules: try rules(), gesture: .click)
        XCTAssertEqual(off.notice, .couldNotTurnOn)

        transport.accepts = true
        let due = try connectedStore(transport, "reconfirm_due")
        transport.accepts = false
        due.keepOn(gesture: .click)
        XCTAssertEqual(due.notice, .couldNotTurnOn)

        transport.accepts = true
        let on = try connectedStore(transport, "on")
        transport.accepts = false
        on.turnOff()
        XCTAssertEqual(on.notice, .couldNotTurnOff)
    }

    func testANewStateClearsTheNoteAboutTheLastAttempt() throws {
        let store = try connectedStore(transport, "off")
        transport.accepts = false
        store.turnOn(rules: try rules(), gesture: .click)
        XCTAssertNotNil(store.notice, "harness")
        store.handle(try PerriAutoGoldens.frame("on"))
        XCTAssertNil(store.notice)
    }

    // MARK: Recent

    func testLoadingTheLogAsksForTwentyAndKeepsWhatCame() throws {
        let store = try connectedStore(transport, "on")
        store.loadLog()
        XCTAssertEqual(transport.logs.map { $0.limit }, [20])
        let rows = try PerriAutoGoldens.goldenRows()
        store.handle(try PerriAutoGoldens.rowsFrame(rows, requestId: transport.logs[0].request))
        XCTAssertEqual(store.logRows.map(\.event), rows.compactMap { $0["event"] as? String })
    }
}

// MARK: - The row and its sheet

final class PerriAutoRowTests: MouseQueueTestCase {

    private final class Presented { var sheets: [PerriAutoModeSheet] = [] }

    private struct Rig {
        let transport: AutoFakeTransport
        let store: PerriAutoStore
        let row: PerriAutoModeRow
        let window: NSWindow
        let clock: DSSClock
        let presented: Presented
    }

    private var windows: [NSWindow] = []
    private var rigs: [Rig] = []

    override func tearDown() {
        for rig in rigs { rig.presented.sheets.forEach { $0.close() } }
        for window in windows {
            window.contentView = nil
            window.close()
        }
        rigs = []
        windows = []
        super.tearDown()
    }

    private func makeRig(_ state: String = "off", voiceOver: Bool = false,
                         _ mutate: (inout [String: Any]) -> Void = { _ in }) throws -> Rig {
        let transport = AutoFakeTransport()
        let store = try connectedStore(transport, state, mutate)
        let clock = DSSClock()
        let presented = Presented()
        let window = GestureFixtures.offscreenWindow(size: NSSize(width: 640, height: 480))
        windows.append(window)
        let row = PerriAutoModeRow(store: store, gate: DSS.gate(voiceOver: voiceOver, clock: clock), host: "kobe",
                                   timeZone: utc, now: { testNow },
                                   present: { sheet, _ in
                                       presented.sheets.append(sheet)
                                       if let sheetWindow = sheet.window { putOffScreen(sheetWindow) }
                                   })
        DSS.host(row, in: window)
        row.render()
        DSS.pump()
        transport.clear()
        let rig = Rig(transport: transport, store: store, row: row, window: window, clock: clock, presented: presented)
        rigs.append(rig)
        return rig
    }

    private func daemonSays(_ rig: Rig, _ message: ServerMsg) {
        rig.store.handle(message)
        rig.row.render()
        DSS.pump()
    }

    private func makeCurrent(_ event: NSEvent, file: StaticString = #filePath, line: UInt = #line) {
        _ = NSApplication.shared
        NSApp.postEvent(event, atStart: true)
        _ = NSApp.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 1), inMode: .default, dequeue: true)
        XCTAssertEqual(NSApp.currentEvent?.type, event.type, "could not make the event current", file: file, line: line)
    }

    /// Another process presses `button` through Accessibility while a person's recent click is still current.
    private func pressThroughAccessibility(_ button: NSButton, _ rig: Rig) {
        makeCurrent(GestureFixtures.mouse(.leftMouseUp, in: rig.window))
        _ = button.accessibilityPerformPress()
        DSS.pump()
    }

    private func personClicks(_ button: PersonPressButton, _ rig: Rig) {
        DSS.humanClick(button, in: rig.window, clock: rig.clock)
        DSS.pump()
    }

    /// A person presses Turn on… and the sheet goes up.
    private func openSheet(_ rig: Rig, file: StaticString = #filePath, line: UInt = #line) throws
        -> PerriAutoModeSheet {
        let button = try XCTUnwrap(rig.row.turnOnButton, "no Turn on\u{2026}", file: file, line: line)
        personClicks(button, rig)
        return try XCTUnwrap(rig.row.sheet, "no sheet", file: file, line: line)
    }

    private func pressTurnOn(_ sheet: PerriAutoModeSheet, _ rig: Rig, clickCount: Int = 1,
                             file: StaticString = #filePath, line: UInt = #line) throws {
        let button = try XCTUnwrap(sheet.turnOnButton, file: file, line: line)
        let window = try XCTUnwrap(sheet.window, file: file, line: line)
        DSS.humanClick(button, in: window, clickCount: clickCount, clock: rig.clock)
        DSS.pump()
    }

    private func assertNothingHappened(_ rig: Rig, _ what: String, file: StaticString = #filePath,
                                       line: UInt = #line) {
        XCTAssertNil(rig.row.sheet, "\(what): no sheet", file: file, line: line)
        XCTAssertTrue(rig.presented.sheets.isEmpty, "\(what): nothing put up", file: file, line: line)
        XCTAssertTrue(rig.transport.changedNothing, "\(what): nothing sent", file: file, line: line)
    }

    // MARK: What the row shows

    func testItOffersWhatCanBeDoneInEachState() throws {
        let cases: [(state: String, turnOn: Bool, keepOn: Bool, turnOff: Bool)] = [
            ("off", true, false, false),
            ("on", false, false, true),
            ("reconfirm_due", false, true, true),
            ("tripped_github_refused", true, false, false),
            ("lapsed_not_reconfirmed", true, false, false),
            ("unavailable_no_login", false, false, false),
        ]
        for c in cases {
            let row = try makeRig(c.state).row
            XCTAssertEqual(offered(row.turnOnButton), c.turnOn, "\(c.state): Turn on\u{2026}")
            XCTAssertEqual(offered(row.keepOnButton), c.keepOn, "\(c.state): Keep it on")
            XCTAssertEqual(offered(row.turnOffButton), c.turnOff, "\(c.state): Turn off")
        }
    }

    func testItWritesTheStateTheDetailAndTheBanner() throws {
        let rig = try makeRig("reconfirm_due")
        let text = shownText(rig.row)
        let model = rig.row.model
        XCTAssertTrue(text.contains("Auto mode on"), text)
        XCTAssertTrue(text.contains("posts Perri's recommendations without asking"), text)
        XCTAssertTrue(text.contains(try XCTUnwrap(model.detailLine)), text)
        XCTAssertTrue(text.contains(try XCTUnwrap(model.bannerLine)), text)
        XCTAssertEqual(rig.row.turnOffButton?.title, "Turn off")
        XCTAssertEqual(rig.row.keepOnButton?.title, "Keep it on")
    }

    func testItFollowsTheStoreOnItsOwn() throws {
        let rig = try makeRig("off")
        XCTAssertEqual(rig.row.turnOnButton?.title, "Turn on\u{2026}", "harness")
        rig.store.handle(try PerriAutoGoldens.frame("on"))
        DSS.waitUntil { offered(rig.row.turnOffButton) && shownText(rig.row).contains("Auto mode on") }
        XCTAssertFalse(offered(rig.row.turnOnButton))
    }

    func testItIsHiddenForADaemonWithoutAutoMode() {
        let store = makeStore(AutoFakeTransport())
        store.connectionChanged(connected: true, supported: false)
        let row = PerriAutoModeRow(store: store, host: "kobe", present: { _, _ in })
        row.render()
        XCTAssertTrue(row.isHidden)
    }

    func testWhenTheConnectionDropsItSaysSoAndOffersNothing() throws {
        let rig = try makeRig("on")
        XCTAssertFalse(rig.row.isHidden, "harness")
        rig.store.connectionChanged(connected: false, supported: false)
        rig.row.render()
        XCTAssertFalse(rig.row.isHidden)
        XCTAssertTrue(shownText(rig.row).contains("Auto mode: not connected to the Nostromo daemon"),
                      shownText(rig.row))
        XCTAssertFalse(offered(rig.row.turnOnButton))
        XCTAssertFalse(offered(rig.row.keepOnButton))
        XCTAssertFalse(offered(rig.row.turnOffButton))
    }

    // MARK: Turn on… is for a person

    func testAPersonsClickOnTurnOnPutsUpTheSheetAndSendsNothingYet() throws {
        let rig = try makeRig()
        let sheet = try openSheet(rig)
        XCTAssertEqual(rig.presented.sheets.count, 1)
        XCTAssertTrue(rig.presented.sheets.first === sheet)
        XCTAssertTrue(rig.transport.changedNothing)
    }

    func testAProgrammaticClickPutsUpNoSheet() throws {
        let rig = try makeRig()
        makeCurrent(GestureFixtures.mouse(.leftMouseUp, in: rig.window))
        try XCTUnwrap(rig.row.turnOnButton).performClick(nil)
        DSS.pump()
        assertNothingHappened(rig, "performClick from code")
    }

    func testAnAppControlClickPutsUpNoSheetEvenWithVoiceOverOn() throws {
        let rig = try makeRig(voiceOver: true)
        let button = try XCTUnwrap(rig.row.turnOnButton)
        let marked = try GestureFixtures.marked(
            GestureFixtures.mouse(.leftMouseUp, in: rig.window, timestamp: rig.clock.now))
        button.whileHandling(marked) { button.performClick(nil) }
        DSS.pump()
        assertNothingHappened(rig, "an app-control click")
    }

    func testAStaleClickPutsUpNoSheet() throws {
        let rig = try makeRig()
        let button = try XCTUnwrap(rig.row.turnOnButton)
        let old = GestureFixtures.mouse(.leftMouseUp, in: rig.window, timestamp: rig.clock.now - 10)
        button.whileHandling(old) { button.performClick(nil) }
        DSS.pump()
        assertNothingHappened(rig, "a stale click")
    }

    func testAnAccessibilityPressWithVoiceOverOffPutsUpNoSheet() throws {
        let rig = try makeRig(voiceOver: false)
        pressThroughAccessibility(try XCTUnwrap(rig.row.turnOnButton), rig)
        assertNothingHappened(rig, "an Accessibility press")
    }

    func testAnAccessibilityPressWithVoiceOverOnPutsUpTheSheet() throws {
        let rig = try makeRig(voiceOver: true)
        pressThroughAccessibility(try XCTUnwrap(rig.row.turnOnButton), rig)
        XCTAssertNotNil(rig.row.sheet)
        XCTAssertEqual(rig.presented.sheets.count, 1)
        XCTAssertTrue(rig.transport.changedNothing)
    }

    // MARK: What the sheet shows

    func testTheFirstTimeAtThisMacTheSheetShowsEveryRule() throws {
        let rig = try makeRig("off")
        let sheet = try openSheet(rig)
        let text = sheet.texts.joined(separator: "\n")
        XCTAssertFalse(sheet.isShort)
        XCTAssertEqual(sheet.rules?.version, 1)
        XCTAssertTrue(text.contains(sheetTitle), text)
        XCTAssertTrue(text.contains(fullBody), text)
        for line in try XCTUnwrap(PerriAutoRules.rules(for: 1)).macLines(account: "octocat", hostEgress: .work) {
            XCTAssertTrue(text.contains(line), "missing: \(line)")
        }
        XCTAssertEqual(sheet.turnOnButton?.title, "Turn on")
        XCTAssertEqual(sheet.cancelButton.title, "Cancel")
        XCTAssertNotEqual(sheet.turnOnButton?.keyEquivalent, "\r", "a stray Return must not turn it on")
    }

    func testAfterTheRulesChangedNotConfiguredShowsTheFullSheetAgain() throws {
        let rig = try makeRig("lapsed_rules_changed") { $0["configured_at_mac"] = false }
        XCTAssertFalse(try openSheet(rig).isShort)
    }

    func testOnceConfiguredAtThisMacTheSheetIsShortAndPointsAtTheRules() throws {
        let rig = try makeRig("off_by_device")
        let sheet = try openSheet(rig)
        let text = sheet.texts.joined(separator: "\n")
        XCTAssertTrue(sheet.isShort)
        XCTAssertTrue(text.contains(sheetTitle), text)
        XCTAssertTrue(text.contains(shortBody), text)
        XCTAssertFalse(text.contains("when every rule below holds"), text)
        for line in try XCTUnwrap(PerriAutoRules.rules(for: 1)).lines(postsAs: "octocat") {
            XCTAssertFalse(text.contains(line), "the short sheet lists no rule: \(line)")
        }
        XCTAssertNotNil(sheet.turnOnButton)
    }

    func testOnlyAWorkMacsSheetSaysWhatADeviceCanDo() throws {
        for (egress, says) in [("work", true), ("personal", false), ("standalone", false), ("orbital", false)] {
            let rig = try makeRig("off") { $0["host_egress"] = egress }
            let text = try openSheet(rig).texts.joined(separator: "\n")
            XCTAssertEqual(text.contains(workLine), says, egress)
        }
    }

    func testRulesThisAppHasNoWordsForCannotBeTurnedOnFromIt() throws {
        for configured in [false, true] {
            let rig = try makeRig("off") {
                $0["rules_version"] = 2
                $0["scope_digest"] = v2Digest
                $0["configured_at_mac"] = configured
            }
            let sheet = try openSheet(rig)
            XCTAssertNil(sheet.rules)
            XCTAssertNil(sheet.turnOnButton, "configured \(configured)")
            XCTAssertTrue(sheet.texts.joined(separator: "\n").contains(updateLine), "\(sheet.texts)")
            rig.clock.passArmDelay()
            XCTAssertTrue(rig.transport.changedNothing)
        }
    }

    // MARK: The sheet's Turn on

    func testAPersonsSingleClickAfterTheDelayTurnsItOnOnceAndTheSheetGoes() throws {
        let rig = try makeRig()
        let sheet = try openSheet(rig)
        rig.clock.passArmDelay()
        try pressTurnOn(sheet, rig)

        XCTAssertEqual(rig.transport.turnOns.count, 1)
        XCTAssertEqual(rig.transport.turnOns.first?.reconfirm, false)
        XCTAssertEqual(rig.transport.turnOns.first?.digest, v1Digest)
        XCTAssertTrue(rig.transport.turnOffs.isEmpty)
        XCTAssertEqual(sheet.window?.isVisible, false)
    }

    func testAClickBeforeTheSheetHasBeenUpLongEnoughSendsNothing() throws {
        let rig = try makeRig()
        let sheet = try openSheet(rig)
        try pressTurnOn(sheet, rig)
        rig.clock.advance(0.4)
        try pressTurnOn(sheet, rig)
        XCTAssertTrue(rig.transport.changedNothing)

        rig.clock.passArmDelay()
        try pressTurnOn(sheet, rig)
        XCTAssertEqual(rig.transport.turnOns.count, 1, "the same sheet still works a moment later")
    }

    func testTheSecondClickOfADoubleClickSendsNothing() throws {
        let rig = try makeRig()
        let sheet = try openSheet(rig)
        rig.clock.passArmDelay()
        try pressTurnOn(sheet, rig, clickCount: 2)
        XCTAssertTrue(rig.transport.changedNothing)
    }

    func testAProgrammaticClickOnTheSheetSendsNothing() throws {
        let rig = try makeRig()
        let sheet = try openSheet(rig)
        rig.clock.passArmDelay()
        try XCTUnwrap(sheet.turnOnButton).performClick(nil)
        DSS.pump()
        XCTAssertTrue(rig.transport.changedNothing)
    }

    func testAnAppControlClickOnTheSheetSendsNothing() throws {
        let rig = try makeRig(voiceOver: true)
        let button = try XCTUnwrap(rig.row.turnOnButton)
        personClicks(button, rig)
        let sheet = try XCTUnwrap(rig.row.sheet)
        rig.clock.passArmDelay()
        let turnOn = try XCTUnwrap(sheet.turnOnButton)
        let marked = try GestureFixtures.marked(
            GestureFixtures.mouse(.leftMouseUp, in: try XCTUnwrap(sheet.window), timestamp: rig.clock.now))
        turnOn.whileHandling(marked) { turnOn.performClick(nil) }
        DSS.pump()
        XCTAssertTrue(rig.transport.changedNothing)
    }

    func testAVoiceOverPersonCanConfirm() throws {
        let rig = try makeRig(voiceOver: true)
        let sheet = try openSheet(rig)
        rig.clock.passArmDelay()
        _ = try XCTUnwrap(sheet.turnOnButton).accessibilityPerformPress()
        DSS.pump()
        XCTAssertEqual(rig.transport.turnOns.count, 1)
    }

    func testAnAccessibilityPressOnTheSheetWithVoiceOverOffSendsNothing() throws {
        let rig = try makeRig(voiceOver: false)
        let sheet = try openSheet(rig)
        rig.clock.passArmDelay()
        _ = try XCTUnwrap(sheet.turnOnButton).accessibilityPerformPress()
        DSS.pump()
        XCTAssertTrue(rig.transport.changedNothing)
    }

    func testRulesThatChangedWhileTheSheetWasUpAreNotAgreedTo() throws {
        let rig = try makeRig()
        let sheet = try openSheet(rig)
        daemonSays(rig, try PerriAutoGoldens.frame("off") { $0["scope_digest"] = v2Digest })
        rig.transport.clear()
        rig.clock.passArmDelay()
        try pressTurnOn(sheet, rig)

        XCTAssertTrue(rig.transport.changedNothing)
        XCTAssertEqual(rig.transport.gets.count, 1, "asks for the state again")
        XCTAssertEqual(rig.store.notice, .rulesChanged)
        rig.row.render()
        XCTAssertTrue(shownText(rig.row).contains(rulesChangedLine), shownText(rig.row))
    }

    func testCancelSendsNothingAndTheSheetCanBeOpenedAgain() throws {
        let rig = try makeRig()
        let sheet = try openSheet(rig)
        rig.clock.passArmDelay()
        sheet.cancelButton.performClick(nil)
        DSS.pump()
        XCTAssertTrue(rig.transport.changedNothing)
        XCTAssertEqual(sheet.window?.isVisible, false)

        _ = try openSheet(rig)
        XCTAssertEqual(rig.presented.sheets.count, 2)
    }

    // MARK: Keep it on

    func testAPersonsClickOnKeepItOnSendsAReconfirmWithNoSheet() throws {
        let rig = try makeRig("reconfirm_due")
        personClicks(try XCTUnwrap(rig.row.keepOnButton), rig)
        XCTAssertEqual(rig.transport.turnOns.count, 1)
        XCTAssertEqual(rig.transport.turnOns.first?.reconfirm, true)
        XCTAssertEqual(rig.transport.turnOns.first?.digest, v1Digest)
        XCTAssertNil(rig.row.sheet)
        XCTAssertTrue(rig.presented.sheets.isEmpty)
    }

    func testKeepItOnIsForAPerson() throws {
        let rig = try makeRig("reconfirm_due", voiceOver: false)
        let button = try XCTUnwrap(rig.row.keepOnButton)
        // These two first: once a person's click is current, `pressEvent` reads it as the mouse-up of any mouse press.
        let old = GestureFixtures.mouse(.leftMouseUp, in: rig.window, timestamp: rig.clock.now - 10)
        button.whileHandling(old) { button.performClick(nil) }
        let marked = try GestureFixtures.marked(
            GestureFixtures.mouse(.leftMouseUp, in: rig.window, timestamp: rig.clock.now))
        button.whileHandling(marked) { button.performClick(nil) }
        pressThroughAccessibility(button, rig)
        button.performClick(nil)
        DSS.pump()
        XCTAssertTrue(rig.transport.changedNothing)
    }

    func testAVoiceOverPersonCanKeepItOn() throws {
        let rig = try makeRig("reconfirm_due", voiceOver: true)
        pressThroughAccessibility(try XCTUnwrap(rig.row.keepOnButton), rig)
        XCTAssertEqual(rig.transport.turnOns.map(\.reconfirm), [true])
    }

    // MARK: Turn off

    func testTurnOffIsOneClickWithNoConfirmation() throws {
        for state in ["on", "reconfirm_due"] {
            let rig = try makeRig(state)
            try XCTUnwrap(rig.row.turnOffButton).performClick(nil)
            DSS.pump()
            XCTAssertEqual(rig.transport.turnOffs.count, 1, state)
            XCTAssertTrue(rig.transport.turnOns.isEmpty, state)
            XCTAssertNil(rig.row.sheet, state)
            XCTAssertTrue(rig.presented.sheets.isEmpty, state)
        }
    }

    func testTurnOffNeedsNoPerson() throws {
        let rig = try makeRig("on", voiceOver: false)
        let button = try XCTUnwrap(rig.row.turnOffButton)
        pressThroughAccessibility(button, rig)
        XCTAssertEqual(rig.transport.turnOffs.count, 1)
    }

    // MARK: What it says when it cannot

    func testARefusalIsWrittenInTheRow() throws {
        let cases = [("save_failed", "Could not turn on: try again"),
                     ("unavailable", "Auto mode is not available on this Mac"),
                     ("scope_changed", rulesChangedLine)]
        for (error, words) in cases {
            let rig = try makeRig()
            let sheet = try openSheet(rig)
            rig.clock.passArmDelay()
            try pressTurnOn(sheet, rig)
            let request = try XCTUnwrap(rig.transport.turnOns.first?.request)
            daemonSays(rig, try PerriAutoGoldens.frame("off", requestId: request, error: error))
            XCTAssertTrue(shownText(rig.row).contains(words), "\(error): \(shownText(rig.row))")
        }
    }

    func testAVerbThatCouldNotGoIsWrittenInTheRow() throws {
        let rig = try makeRig("on")
        rig.transport.accepts = false
        try XCTUnwrap(rig.row.turnOffButton).performClick(nil)
        rig.row.render()
        XCTAssertTrue(shownText(rig.row).contains("Could not turn off: try again"), shownText(rig.row))
    }

    func testKeepingOnRulesThisAppCannotShowSaysToUpdate() throws {
        let rig = try makeRig("reconfirm_due") {
            $0["rules_version"] = 2
            $0["scope_digest"] = v2Digest
        }
        personClicks(try XCTUnwrap(rig.row.keepOnButton), rig)
        rig.row.render()
        XCTAssertTrue(rig.transport.changedNothing)
        XCTAssertTrue(shownText(rig.row).contains(updateLine), shownText(rig.row))
    }
}

// MARK: - In the Perri pane and in Settings

final class PerriAutoPlacementTests: MouseQueueTestCase {

    private var transport = AutoFakeTransport()
    private var windows: [NSWindow] = []

    override func setUp() {
        super.setUp()
        transport = AutoFakeTransport()
        windows = []
    }

    override func tearDown() {
        for window in windows {
            window.contentViewController = nil
            window.contentView = nil
            window.close()
        }
        windows = []
        super.tearDown()
    }

    private func window() -> NSWindow {
        let window = GestureFixtures.offscreenWindow(size: NSSize(width: 640, height: 900))
        windows.append(window)
        return window
    }

    // MARK: The pane

    private func makePane(_ auto: PerriAutoStore?) -> PerriDecisionsPaneView {
        let decisions = PerriDecisionsStore(transport: nil)
        decisions.connectionChanged(connected: true, decisionsSupported: true, runSupported: true)
        let pane = PerriDecisionsPaneView(store: decisions, autoStore: auto, gate: PersonGate(), host: "kobe",
                                          queueWaiting: 3, timeZone: utc, doneExpanded: PerriDoneExpanded())
        DSS.host(pane, in: window())
        DSS.pump()
        return pane
    }

    func testAutoModeIsTheFirstThingInThePaneAboveTheReviewCard() throws {
        let pane = makePane(try connectedStore(transport, "on"))
        let row = try XCTUnwrap(pane.autoRow)
        XCTAssertTrue(pane.arrangedSubviews.first === row)
        XCTAssertTrue(pane.arrangedSubviews.dropFirst().first === pane.reviewCard)
        XCTAssertFalse(row.isHidden)
        XCTAssertTrue(shownText(row).contains("Auto mode on"), shownText(row))
    }

    func testThePaneHidesTheRowForADaemonWithoutAutoMode() throws {
        let store = makeStore(transport)
        store.connectionChanged(connected: true, supported: false)
        let pane = makePane(store)
        XCTAssertTrue(try XCTUnwrap(pane.autoRow).isHidden)
    }

    func testTheRowAppearsWhenTheDaemonTurnsOutToHaveAutoMode() throws {
        let store = makeStore(transport)
        let pane = makePane(store)
        let row = try XCTUnwrap(pane.autoRow)
        XCTAssertTrue(row.isHidden, "harness")
        store.connectionChanged(connected: true, supported: true)
        store.handle(try PerriAutoGoldens.frame("off"))
        DSS.waitUntil { !row.isHidden && shownText(row).contains("Auto mode: off") }
    }

    func testAPaneGivenNoAutoStoreStartsWithTheReviewCard() {
        let pane = makePane(nil)
        XCTAssertNil(pane.autoRow)
        XCTAssertTrue(pane.arrangedSubviews.first === pane.reviewCard)
    }

    // MARK: Settings

    private func makeSection(_ store: PerriAutoStore) -> PerriAutoSettingsSection {
        let section = PerriAutoSettingsSection(store: store, gate: PersonGate())
        DSS.host(section, in: window())
        section.render()
        DSS.pump()
        return section
    }

    private func allText(_ views: [NSView]) -> [String] { views.map(shownText) }

    private func postedRows(_ numbers: ClosedRange<Int>) throws -> [[String: Any]] {
        let posted = try XCTUnwrap(try PerriAutoGoldens.goldenRows().first { $0["event"] as? String == "posted" })
        return numbers.map { number in
            var row = posted
            row["number"] = number
            return row
        }
    }

    private func give(_ rows: [[String: Any]], to store: PerriAutoStore, _ section: PerriAutoSettingsSection) throws {
        store.handle(try PerriAutoGoldens.rowsFrame(rows, requestId: transport.logs.last?.request ?? "none"))
        section.render()
        DSS.pump()
    }

    func testWithoutTheFeatureSettingsSaysItNeedsAnUpdateAndCanDoNothing() {
        let store = makeStore(transport)
        store.connectionChanged(connected: true, supported: false)
        let section = makeSection(store)
        XCTAssertFalse(section.isHidden)
        XCTAssertTrue(shownText(section).contains(needsDaemonLine), shownText(section))
        for button in allButtons(section) where offered(button) {
            XCTAssertFalse(button.isEnabled, "\(button.title) must not be pressable")
        }
        XCTAssertTrue(transport.sentNothing)
    }

    func testSettingsShowsTheStateAndTheRules() throws {
        let store = try connectedStore(transport, "off")
        let section = makeSection(store)
        let text = shownText(section)
        XCTAssertTrue(text.contains("Auto mode: off"), text)
        for line in try XCTUnwrap(PerriAutoRules.rules(for: 1)).macLines(account: "octocat", hostEgress: .work) {
            XCTAssertTrue(text.contains(line), "missing: \(line)")
        }
        XCTAssertTrue(offered(section.row.turnOnButton))
    }

    func testShowingSettingsAsksForTheLogAndAChangeOfStateAsksAgain() throws {
        let store = try connectedStore(transport, "on")
        let section = makeSection(store)
        XCTAssertFalse(transport.logs.isEmpty)
        XCTAssertTrue(transport.logs.allSatisfy { $0.limit == 20 })

        let asked = transport.logs.count
        try give(try postedRows(1...2), to: store, section)
        XCTAssertEqual(transport.logs.count, asked, "the rows arriving is not a reason to ask for them again")

        store.handle(try PerriAutoGoldens.frame("off_by_device"))
        section.render()
        DSS.waitUntil { self.transport.logs.count > asked }
    }

    func testRecentListsAtMostTwentyNewestFirst() throws {
        let store = try connectedStore(transport, "on")
        let section = makeSection(store)
        try give(try postedRows(101...125), to: store, section)

        let rows = allText(section.recentRows)
        XCTAssertEqual(rows.count, 20)
        XCTAssertTrue(rows.first?.contains("Approved owner/repo #125") ?? false, "\(rows)")
        XCTAssertTrue(rows.last?.contains("#106") ?? false, "\(rows)")
        XCTAssertFalse(rows.contains { $0.contains("#105") }, "the older ones are not listed")
    }

    func testOnlyAPostedReviewInAPlainlyNamedRepositoryHasALink() throws {
        let store = try connectedStore(transport, "on")
        let section = makeSection(store)
        var rows = try postedRows(1...2)
        rows[1]["repo"] = "owner/repo/../elsewhere"
        rows += try PerriAutoGoldens.goldenRows().filter { $0["event"] as? String != "posted" }
        try give(rows, to: store, section)

        XCTAssertEqual(section.recentRows.count, rows.count)
        XCTAssertEqual(section.linkButtons.count, 1)
    }

    func testAutoModeSitsInTheDevicesTabRightAfterPerriFromDevices() {
        let approvals = DeviceAdminModel(transport: nil)
        let vc = DevicesSettingsViewController(sharing: DeviceSharingStore(transport: DSSTransport()),
                                               approvals: approvals, auto: makeStore(transport), gate: PersonGate())
        _ = vc.view
        XCTAssertEqual(vc.sections.count, 5)
        XCTAssertTrue(vc.sections[3] === vc.perriSection)
        XCTAssertTrue(vc.sections[4] === vc.autoSection)
    }
}
