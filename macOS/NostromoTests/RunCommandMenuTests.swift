import XCTest
import AppKit

// Terminal > Run Command... (⌥⌘R): when the menu item is on, and what it does.
//
// Contract in brief:
//   * It is on only while the daemon is connected and the key window is a main window (it has a focus).
//     A task panel, a sheet or no window at all turns it off.
//   * It opens the sheet only for a person: a synthetic key or click (app-control), a stale event and an
//     Accessibility press with VoiceOver off open nothing and are reported to the daemon as a `menu`
//     refusal, once. A person's choice from the menu bar (whose click belongs to the menu's own window),
//     their ⌥⌘R, a VoiceOver press and the QA instance's synthetic input open it, once.
//   * The Terminal menu holds "Run Command…" right after "New Remote Shell…", on ⌥⌘R, and nothing else uses ⌥⌘R.
//   * It also holds "Let Agents Offer Commands to Run" right after the staging switch, with no shortcut.
//
// The real sheet is not opened here (`RunCommandSheetTests` drives it): `present` is the seam, and a window
// whose content is a real `MainLayout` stands for a main window.

final class RunCommandMenuTests: MouseQueueTestCase {

    private var windows: [NSWindow] = []

    override func tearDown() {
        for window in windows {
            window.orderOut(nil)
            window.contentView = nil
            window.close()
        }
        windows = []
        super.tearDown()
    }

    private func makeMainWindow() -> (window: NSWindow, layout: MainLayout) {
        _ = NSApplication.shared
        let name = "RunCommandMenuTests-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: name)!
        addTeardownBlock { defaults.removePersistentDomain(forName: name) }
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(name)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        let env = SidebarController.Environment(defaults: defaults, reduceMotion: { true },
                                                reduceTransparency: { false }, increaseContrast: { false })
        let layout = MainLayout(windowIndex: 0, displayUUID: "menu-\(UUID().uuidString)",
                                focusStore: FocusStore(storageURL: dir.appendingPathComponent("focuses.json")),
                                sidebarEnvironment: env)
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1000, height: 700), styleMask: [.titled],
                              backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.animationBehavior = .none
        window.contentView = layout
        window.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        window.alphaValue = 0
        window.orderFrontRegardless()
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))
        windows.append(window)
        return (window, layout)
    }

    private func makePlainWindow() -> NSWindow {
        let window = GestureFixtures.offscreenWindow()
        windows.append(window)
        return window
    }

    /// Calls `perform` with a `present` that counts and records what it was asked to open on.
    private struct Attempt {
        let opened: Bool
        let presented: [MainLayout]
    }

    private func attemptMenu(_ rig: RunStoreRig, keyWindow: NSWindow?, connected: Bool = true, advertised: Bool = true,
                         operatorVerified: Bool = true, event: NSEvent?,
                         voiceOver: Bool = false, allowsSynthetic: Bool = false) -> Attempt {
        var presented: [MainLayout] = []
        let opened = RunCommandMenu.perform(keyWindow: keyWindow, connected: connected, advertised: advertised,
                                            operatorVerified: operatorVerified, event: event,
                                            gate: rig.gate(voiceOver: voiceOver, allowsSynthetic: allowsSynthetic),
                                            present: { presented.append($0) })
        return Attempt(opened: opened, presented: presented)
    }

    // MARK: When the item is on

    func testTheItemIsOnForAMainWindowWhileConnected() {
        let main = makeMainWindow()
        XCTAssertTrue(RunCommandMenu.validate(keyWindow: main.window, connected: true))
    }

    func testTheItemIsOffWhileTheDaemonIsNotConnected() {
        let main = makeMainWindow()
        XCTAssertFalse(RunCommandMenu.validate(keyWindow: main.window, connected: false))
    }

    func testTheItemIsOffWhenTheKeyWindowIsNotAMainWindow() {
        XCTAssertFalse(RunCommandMenu.validate(keyWindow: makePlainWindow(), connected: true), "a window with no focus")
        XCTAssertFalse(RunCommandMenu.validate(keyWindow: nil, connected: true), "no key window")
    }

    // MARK: What it does

    func testAPersonsMenuChoiceOpensTheSheetOnTheKeyWindowsFocusOnce() {
        let rig = RunStoreRig()
        let main = makeMainWindow()
        // A choice from the menu bar carries the click that tracked the menu: it belongs to the menu's window.
        let menuWindow = makePlainWindow()

        let attempt = attemptMenu(rig, keyWindow: main.window, event: RunEvents.human(in: menuWindow))

        XCTAssertTrue(attempt.opened)
        XCTAssertEqual(attempt.presented.count, 1)
        XCTAssertTrue(attempt.presented.first === main.layout, "the sheet opens on the key window's layout")
        XCTAssertTrue(rig.sent.frames.isEmpty, "a person's choice is not reported")
    }

    func testAPersonsKeyboardShortcutOpensTheSheetOnce() {
        let rig = RunStoreRig()
        let main = makeMainWindow()

        let attempt = attemptMenu(rig, keyWindow: main.window, event: RunEvents.humanKey(in: main.window, characters: "r", keyCode: 15))

        XCTAssertTrue(attempt.opened)
        XCTAssertEqual(attempt.presented.count, 1)
        XCTAssertTrue(rig.sent.frames.isEmpty)
    }

    func testAnEventAppControlStampedOpensNothingAndIsReportedOnceAsAMenuRefusal() throws {
        let rig = RunStoreRig()
        let main = makeMainWindow()

        let attempt = attemptMenu(rig, keyWindow: main.window, event: try RunEvents.appControl(in: main.window))

        XCTAssertFalse(attempt.opened)
        XCTAssertEqual(attempt.presented.count, 0, "a synthetic key or click must not open the sheet")
        XCTAssertEqual(rig.sent.refusalReports, [.menu])
        XCTAssertEqual(rig.sent.frames.count, 1)
    }

    func testAnEventFromAnAppControlRequestInProgressOpensNothingEvenIfItLooksHuman() {
        let rig = RunStoreRig()
        let main = makeMainWindow()
        SyntheticInputGate.begin()
        addTeardownBlock { SyntheticInputGate.end() }

        let attempt = attemptMenu(rig, keyWindow: main.window, event: RunEvents.humanKey(in: main.window))

        XCTAssertEqual(attempt.presented.count, 0)
        XCTAssertEqual(rig.sent.refusalReports, [.menu])
    }

    func testAStaleEventOpensNothingAndIsReportedOnceAsAMenuRefusal() {
        let rig = RunStoreRig()
        let main = makeMainWindow()

        let attempt = attemptMenu(rig, keyWindow: main.window, event: RunEvents.stale(in: main.window))

        XCTAssertFalse(attempt.opened)
        XCTAssertEqual(attempt.presented.count, 0)
        XCTAssertEqual(rig.sent.refusalReports, [.menu])
    }

    func testAnAccessibilityPressWithVoiceOverOffOpensNothingAndIsReportedOnceAsAMenuRefusal() {
        let rig = RunStoreRig()
        let main = makeMainWindow()

        let attempt = attemptMenu(rig, keyWindow: main.window, event: nil)

        XCTAssertFalse(attempt.opened)
        XCTAssertEqual(attempt.presented.count, 0)
        XCTAssertEqual(rig.sent.refusalReports, [.menu])
    }

    func testAnAccessibilityPressOpensTheSheetWhenVoiceOverIsOn() {
        let rig = RunStoreRig()
        let main = makeMainWindow()

        let attempt = attemptMenu(rig, keyWindow: main.window, event: nil, voiceOver: true)

        XCTAssertTrue(attempt.opened)
        XCTAssertEqual(attempt.presented.count, 1)
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    func testTheQAInstanceLetsSyntheticInputOpenTheSheet() throws {
        let rig = RunStoreRig()
        let main = makeMainWindow()

        let attempt = attemptMenu(rig, keyWindow: main.window, event: try RunEvents.appControl(in: main.window),
                              allowsSynthetic: true)

        XCTAssertTrue(attempt.opened)
        XCTAssertEqual(attempt.presented.count, 1)
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    func testARefusedAttemptDoesNotStopAPersonsNextOne() throws {
        let rig = RunStoreRig()
        let main = makeMainWindow()
        _ = attemptMenu(rig, keyWindow: main.window, event: try RunEvents.appControl(in: main.window))

        let attempt = attemptMenu(rig, keyWindow: main.window, event: RunEvents.humanKey(in: main.window))

        XCTAssertEqual(attempt.presented.count, 1)
    }

    func testWhileDisconnectedNothingOpensAndNothingIsReported() {
        let rig = RunStoreRig()
        let main = makeMainWindow()

        let attempt = attemptMenu(rig, keyWindow: main.window, connected: false, event: RunEvents.humanKey(in: main.window))

        XCTAssertFalse(attempt.opened)
        XCTAssertEqual(attempt.presented.count, 0)
        XCTAssertTrue(rig.sent.frames.isEmpty)
    }

    func testWithNoMainWindowKeyNothingOpensAndNothingIsReported() {
        let rig = RunStoreRig()
        let plain = makePlainWindow()

        let attempt = attemptMenu(rig, keyWindow: plain, event: RunEvents.humanKey(in: plain))
        let none = attemptMenu(rig, keyWindow: nil, event: RunEvents.humanKey(in: plain))

        XCTAssertFalse(attempt.opened || none.opened)
        XCTAssertEqual(attempt.presented.count + none.presented.count, 0)
        XCTAssertTrue(rig.sent.frames.isEmpty)
    }

    // MARK: The menu

    private func terminalMenu() throws -> NSMenu {
        _ = NSApplication.shared
        let main = MainMenu.make(target: nil)
        return try XCTUnwrap(main.items.first { $0.submenu?.title == "Terminal" }?.submenu, "no top-level Terminal menu")
    }

    func testTheTerminalMenuHasRunCommandRightAfterNewRemoteShellOnOptionCommandR() throws {
        let terminal = try terminalMenu()
        let titles = terminal.items.map(\.title)
        let remote = try XCTUnwrap(titles.firstIndex(of: "New Remote Shell\u{2026}"), "\(titles)")
        let run = try XCTUnwrap(titles.firstIndex(of: "Run Command\u{2026}"), "Terminal has no Run Command\u{2026}: \(titles)")

        XCTAssertEqual(run, remote + 1, "directly after New Remote Shell\u{2026}: \(titles)")
        let item = terminal.items[run]
        XCTAssertEqual(item.keyEquivalent.lowercased(), "r")
        XCTAssertEqual(item.keyEquivalentModifierMask.intersection(.deviceIndependentFlagsMask), [.command, .option])
        XCTAssertEqual(item.action, #selector(MainMenuActions.runCommand(_:)))
    }

    /// Every menu item under `menu`, at any depth.
    private func allItems(in menu: NSMenu) -> [NSMenuItem] {
        menu.items.flatMap { [$0] + ($0.submenu.map(allItems) ?? []) }
    }

    func testTheTerminalMenuHasTheOfferedCommandsSwitchRightAfterTheStagingSwitchWithNoShortcut() throws {
        let terminal = try terminalMenu()
        let titles = terminal.items.map(\.title)
        let staging = try XCTUnwrap(titles.firstIndex(of: "Let Agents Stage Commands in Terminals"), "\(titles)")
        let offers = try XCTUnwrap(titles.firstIndex(of: "Let Agents Offer Commands to Run"),
                                   "Terminal has no \"Let Agents Offer Commands to Run\": \(titles)")

        XCTAssertEqual(offers, staging + 1, "directly after the staging switch: \(titles)")
        let item = terminal.items[offers]
        XCTAssertEqual(item.action, #selector(MainMenuActions.toggleCommandOffers(_:)))
        XCTAssertEqual(item.keyEquivalent, "", "a switch an agent could flip with a key must not have a shortcut")
        XCTAssertNil(item.submenu)
    }

    func testTheOfferedCommandsSwitchIsInTheMenuBarOnceAndOnlyInTheTerminalMenu() throws {
        _ = NSApplication.shared
        let main = MainMenu.make(target: nil)
        let found = allItems(in: main).filter { $0.title == "Let Agents Offer Commands to Run" }
        XCTAssertEqual(found.count, 1, "exactly one item has that title")

        let terminal = try terminalMenu()
        XCTAssertTrue(terminal.items.contains { $0.title == "Let Agents Offer Commands to Run" },
                      "and it is directly in the Terminal menu, not nested")
        let bySelector = allItems(in: main).filter { $0.action == #selector(MainMenuActions.toggleCommandOffers(_:)) }
        XCTAssertEqual(bySelector.map(\.title), ["Let Agents Offer Commands to Run"])
        XCTAssertEqual(CommandOfferMenu.itemTitle, "Let Agents Offer Commands to Run")
    }

    func testTheAppDelegateHandsTheMenuItemTheCurrentEventAndValidatesItThroughTheMenuRules() throws {
        // `AppDelegate` is not built into the test bundle, so what it does with the item is read from source: it
        // must pass the event that triggered the item (not nil, not one it made up) and ask `RunCommandMenu`.
        let url = RunCommandFixtures.repoRoot().appendingPathComponent("macOS/Nostromo/AppDelegate.swift")
        let source = try String(contentsOf: url, encoding: .utf8)

        let start = try XCTUnwrap(source.range(of: "func runCommand(_ sender: Any?)"), "AppDelegate has no runCommand(_:)")
        let body = String(source[start.upperBound...].prefix(600))
        XCTAssertTrue(body.contains("RunCommandMenu.perform("), body)
        XCTAssertTrue(body.contains("event: NSApp.currentEvent"), "the person-only gate needs the real event:\n\(body)")

        let validate = try XCTUnwrap(source.range(of: "menuItem.action == #selector(runCommand(_:))"),
                                     "validateMenuItem has no case for runCommand")
        XCTAssertTrue(source[validate.upperBound...].prefix(500).contains("RunCommandMenu.disabledReason("))
    }

    // MARK: Why the item is off

    private let allReasons = [RunCommandMenu.noFocusReason, RunCommandMenu.notConnectedReason,
                              RunCommandMenu.notVerifiedReason, RunCommandMenu.notAdvertisedReason]

    func testTheItemHasNoReasonToBeOffWhenEverythingIsInPlace() {
        let main = makeMainWindow()

        XCTAssertNil(RunCommandMenu.disabledReason(keyWindow: main.window, connected: true, advertised: true,
                                                   operatorVerified: true))
    }

    func testEachReasonTheItemIsOffIsDistinctAndNotEmpty() {
        XCTAssertTrue(allReasons.allSatisfy { !$0.isEmpty }, "\(allReasons)")
        XCTAssertEqual(Set(allReasons).count, allReasons.count, "two reasons say the same thing: \(allReasons)")
    }

    func testTheReasonForANonMainWindowIsThatThereIsNoFocus() {
        XCTAssertEqual(RunCommandMenu.disabledReason(keyWindow: makePlainWindow(), connected: true), RunCommandMenu.noFocusReason)
        XCTAssertEqual(RunCommandMenu.disabledReason(keyWindow: nil, connected: true), RunCommandMenu.noFocusReason)
    }

    func testTheReasonWhileTheDaemonIsNotConnectedIsThatItIsNotConnected() {
        let main = makeMainWindow()
        XCTAssertEqual(RunCommandMenu.disabledReason(keyWindow: main.window, connected: false),
                       RunCommandMenu.notConnectedReason)
    }

    func testTheReasonWhenTheDaemonHasNotVerifiedThisAppIsThatItIsNotVerified() {
        let main = makeMainWindow()
        XCTAssertEqual(RunCommandMenu.disabledReason(keyWindow: main.window, connected: true, operatorVerified: false),
                       RunCommandMenu.notVerifiedReason)
    }

    func testTheReasonWhenTheDaemonDoesNotAdvertiseRunCommandIsThatItIsTooOld() {
        let main = makeMainWindow()
        XCTAssertEqual(RunCommandMenu.disabledReason(keyWindow: main.window, connected: true, advertised: false),
                       RunCommandMenu.notAdvertisedReason)
    }

    func testValidateAgreesWithTheReasonInEveryCase() {
        let main = makeMainWindow()
        let plain = makePlainWindow()
        for window in [main.window, plain] {
            for connected in [true, false] {
                for advertised in [true, false] {
                    for verified in [true, false] {
                        let reason = RunCommandMenu.disabledReason(keyWindow: window, connected: connected,
                                                                   advertised: advertised, operatorVerified: verified)
                        let valid = RunCommandMenu.validate(keyWindow: window, connected: connected,
                                                            advertised: advertised, operatorVerified: verified)
                        XCTAssertEqual(valid, reason == nil,
                                       "main: \(window === main.window) connected: \(connected) advertised: \(advertised) verified: \(verified)")
                    }
                }
            }
        }
        XCTAssertTrue(RunCommandMenu.validate(keyWindow: main.window, connected: true, advertised: true, operatorVerified: true))
        XCTAssertFalse(RunCommandMenu.validate(keyWindow: main.window, connected: true, advertised: false))
        XCTAssertFalse(RunCommandMenu.validate(keyWindow: main.window, connected: true, operatorVerified: false))
    }

    func testAnOldDaemonOpensNothingPresentsNothingAndReportsNothing() {
        let rig = RunStoreRig()
        let main = makeMainWindow()

        let attempt = attemptMenu(rig, keyWindow: main.window, advertised: false, event: RunEvents.humanKey(in: main.window))

        XCTAssertFalse(attempt.opened)
        XCTAssertEqual(attempt.presented.count, 0)
        XCTAssertTrue(rig.sent.frames.isEmpty, "\(rig.sent.frames)")
    }

    func testADaemonThatHasNotVerifiedTheAppOpensNothingPresentsNothingAndReportsNothing() {
        let rig = RunStoreRig()
        let main = makeMainWindow()

        let attempt = attemptMenu(rig, keyWindow: main.window, operatorVerified: false,
                                  event: RunEvents.humanKey(in: main.window))

        XCTAssertFalse(attempt.opened)
        XCTAssertEqual(attempt.presented.count, 0)
        XCTAssertTrue(rig.sent.frames.isEmpty, "\(rig.sent.frames)")
    }

    // MARK: What the daemon advertises

    func testRunCommandIsSupportedOnlyWhenTheDaemonListsItsFeature() {
        XCTAssertEqual(NostromodClient.runCommandFeature, "run_command_v1")
        XCTAssertTrue(NostromodClient.supportsRunCommand(features: ["run_command_v1"]))
        XCTAssertTrue(NostromodClient.supportsRunCommand(features: ["tasks", "run_command_v1", "terminal_staging_only_v1"]))
        XCTAssertFalse(NostromodClient.supportsRunCommand(features: nil), "no welcome yet")
        XCTAssertFalse(NostromodClient.supportsRunCommand(features: []))
        XCTAssertFalse(NostromodClient.supportsRunCommand(features: ["tasks", "terminal_staging_only_v1"]))
        XCTAssertFalse(NostromodClient.supportsRunCommand(features: ["run_command_v2", "run_command", "RUN_COMMAND_V1"]),
                       "only the exact feature name counts")
    }

    func testAClientReportsWhetherItsDaemonAdvertisedRunCommand() {
        let client = NostromodClient(socketPath: "/dev/null")

        client.setAdvertisedFeaturesForTesting(["run_command_v1"])
        XCTAssertTrue(client.daemonAdvertisesRunCommand)

        client.setAdvertisedFeaturesForTesting([])
        XCTAssertFalse(client.daemonAdvertisesRunCommand)

        client.setAdvertisedFeaturesForTesting(["tasks"])
        XCTAssertFalse(client.daemonAdvertisesRunCommand)
    }

    // MARK: The review of an offered command names the focus that offered it

    /// A main window whose focus store also holds `others`; the window shows Mother.
    private func makeMainWindow(also others: [Focus]) -> (window: NSWindow, layout: MainLayout) {
        _ = NSApplication.shared
        let name = "RunCommandMenuTests-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: name)!
        addTeardownBlock { defaults.removePersistentDomain(forName: name) }
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(name)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        let env = SidebarController.Environment(defaults: defaults, reduceMotion: { true },
                                                reduceTransparency: { false }, increaseContrast: { false })
        let store = FocusStore(storageURL: dir.appendingPathComponent("focuses.json"))
        for focus in others { store.add(focus) }
        let layout = MainLayout(windowIndex: 0, displayUUID: "offer-\(UUID().uuidString)", focusStore: store,
                                sidebarEnvironment: env)
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 1000, height: 700), styleMask: [.titled],
                              backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.animationBehavior = .none
        window.contentView = layout
        window.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        window.alphaValue = 0
        window.orderFrontRegardless()
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))
        windows.append(window)
        addTeardownBlock { layout.runCommandSheet?.dismiss() }
        return (window, layout)
    }

    private let billing = Focus(id: "dyn-billing-1", agentTag: "cody", projectPath: "/Users/dev/billing", isBuiltIn: false,
                                daemonTag: "cody-billing-7", label: "Billing work")

    func testTheReviewOfAnOfferFromAnotherFocusIsLabelledWithThatFocusNotTheActiveOne() throws {
        let main = makeMainWindow(also: [billing])
        let offer = CardOfferFixtures.offer(agent: "cody")
        let review = CardOfferFixtures.review(of: offer, tag: "cody-billing-7")
        XCTAssertNotEqual(main.layout.activeFocusTag, "cody-billing-7", "harness: the window shows another focus")

        main.layout.presentOfferReview(review)

        let sheet = try XCTUnwrap(main.layout.runCommandSheet)
        XCTAssertEqual(sheet.sourceLineText, "Source: Offered by cody in Billing work")
        XCTAssertEqual(sheet.focusLineText, "Focus: Billing work")
        XCTAssertEqual(RunCommandStore.shared.presentingTag, "cody-billing-7", "the sheet is the offering focus's")
        XCTAssertTrue(RunViews.sameBytes(sheet.editor.string, offer.command), "pre-filled with exactly the offered text")
        XCTAssertTrue(RunViews.visibleTexts(in: try XCTUnwrap(sheet.window?.contentView))
            .contains("Source: Offered by cody in Billing work"))
    }

    func testTheReviewOfAnOfferFromAFocusThisWindowDoesNotKnowNamesTheTagNotTheActiveFocus() throws {
        let main = makeMainWindow(also: [billing])
        let review = CardOfferFixtures.review(of: CardOfferFixtures.offer(agent: "cody"), tag: "cody-elsewhere-9")

        main.layout.presentOfferReview(review)

        let sheet = try XCTUnwrap(main.layout.runCommandSheet)
        XCTAssertEqual(sheet.sourceLineText, "Source: Offered by cody in cody-elsewhere-9")
        XCTAssertEqual(sheet.focusLineText, "Focus: cody-elsewhere-9")
        XCTAssertFalse(sheet.focusLineText.contains("Mother"), "never the wrong focus's name")
    }

    func testTheReviewOfAnOfferFromTheActiveFocusStillNamesIt() throws {
        let main = makeMainWindow(also: [billing])
        let review = CardOfferFixtures.review(of: CardOfferFixtures.offer(agent: "cody"), tag: main.layout.activeFocusTag)

        main.layout.presentOfferReview(review)

        let sheet = try XCTUnwrap(main.layout.runCommandSheet)
        XCTAssertEqual(sheet.sourceLineText, "Source: Offered by cody in \(Focus.mother.displayName)")
    }
}
