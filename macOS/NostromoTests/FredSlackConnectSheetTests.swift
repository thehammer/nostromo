import XCTest
import AppKit
import NostromoKit

// Behavioural spec for the "Connect Slack" sheet (job S1e): what it tells the user, when Connect is
// offered, what it does with the daemon's answer, and that the two pasted tokens (secrets) are forgotten
// the moment the sheet closes and never show in any printed form.
//
// The sheet is driven through its public controller with a fake `FredSlackActions`; the fake keeps the
// sign-in completion so a test can answer it as the daemon would. No window is shown, no network, no
// Keychain. Tokens are the obvious fakes.

final class FredSlackConnectSheetTests: MouseQueueTestCase {

    private let userToken = "xoxp-FAKE-0000-user"
    private let appToken = "xapp-FAKE-0000-app"

    private func connectModel(user: String = "", app: String = "") -> FredSlackConnectModel {
        var m = FredSlackConnectModel()
        m.userToken = user
        m.appToken = app
        return m
    }

    private func ok() -> SlackResult { SlackResult(requestId: "r", op: .signIn, ok: true) }
    private func refused(_ reason: SlackRefusal?) -> SlackResult {
        SlackResult(requestId: "r", op: .signIn, ok: false, reason: reason)
    }

    // MARK: - What the sheet says

    func testTheSheetNamesWhatFredCanAndCannotDoWithoutAnyWriteWords() {
        XCTAssertEqual(FredSlackConnectModel.title, "Connect Slack")
        XCTAssertEqual(FredSlackConnectModel.explanation,
                       "Fred will be able to: read your channels, direct messages and threads; mark conversations read when you choose, if the app has that permission. Fred cannot post, react, upload or change anything else in Slack.")
        // The sheet never asks for a permission that writes.
        for word in ["chat:write", "reactions:write", "files:write", "write scope"] {
            XCTAssertFalse(FredSlackConnectModel.explanation.contains(word), word)
        }
    }

    func testTheSheetWalksThroughThreeStepsAndExplainsTheAppToken() {
        XCTAssertEqual(FredSlackConnectModel.appSettingsStep, "1. Open your Slack app's settings")
        XCTAssertEqual(FredSlackConnectModel.userTokenStep, "2. Install App → copy the User OAuth Token (starts xoxp-)")
        XCTAssertEqual(FredSlackConnectModel.appTokenStep,
                       "3. Basic Information → App-Level Tokens → copy the token with connections:write (starts xapp-)")
        XCTAssertEqual(FredSlackConnectModel.appTokenHelp, "Needed for live updates. Without it Fred checks every minute.")
        XCTAssertEqual(FredSlackConnectModel.appSettingsURL, URL(string: "https://api.slack.com/apps"))
    }

    // MARK: - When Connect is offered

    func testConnectIsOfferedOnlyForATokenThatStartsXoxp() {
        for token in ["", "xoxb-FAKE-0000-bot", "xapp-FAKE-0000-app", "XOXP-FAKE-0000-user", "hello", "  "] {
            XCTAssertFalse(connectModel(user: token).canConnect, "'\(token)'")
        }
        XCTAssertTrue(connectModel(user: userToken).canConnect)
        XCTAssertTrue(connectModel(user: userToken + "\n").canConnect, "a pasted trailing newline is fine")
        XCTAssertTrue(connectModel(user: "  " + userToken + " ").canConnect)
    }

    func testTheAppTokenIsOptional() {
        XCTAssertTrue(connectModel(user: userToken, app: "").canConnect)
    }

    func testBeginningAConnectHandsBackTheTrimmedTokensAndOffersNothingWhileItIsOut() throws {
        var m = connectModel(user: "  \(userToken)\n", app: " \(appToken) \n")
        let sent = try XCTUnwrap(m.beginConnect())
        XCTAssertEqual(sent.userToken, userToken)
        XCTAssertEqual(sent.appToken, appToken)
        XCTAssertTrue(m.isConnecting)
        XCTAssertFalse(m.canConnect, "no second request while one is out")
        XCTAssertNil(m.beginConnect())
    }

    func testAnEmptyAppTokenIsSentAsNoAppToken() throws {
        var blank = connectModel(user: userToken, app: "")
        XCTAssertNil(try XCTUnwrap(blank.beginConnect()).appToken)
        var spaces = connectModel(user: userToken, app: "  \n")
        XCTAssertNil(try XCTUnwrap(spaces.beginConnect()).appToken)
    }

    func testBeginningAConnectIsRefusedWhenTheTokenIsNotOffered() {
        var m = connectModel(user: "xoxb-FAKE-0000-bot")
        XCTAssertNil(m.beginConnect())
        XCTAssertFalse(m.isConnecting)
    }

    // MARK: - The daemon's answer

    func testASuccessClearsBothTokensAndClosesTheSheet() {
        var m = connectModel(user: userToken, app: appToken)
        _ = m.beginConnect()
        XCTAssertTrue(m.apply(ok()))
        XCTAssertEqual(m.userToken, "")
        XCTAssertEqual(m.appToken, "")
        XCTAssertNil(m.message)
    }

    func testEachRefusalKeepsTheSheetOpenAndSaysWhatToDo() {
        let words: [SlackRefusal: String] = [
            .badTokenFormat: "That doesn't look like a Slack token.",
            .authFailed: "Slack didn't accept that token.",
            .missingScopes: "The app is missing permissions. Add them in the app's OAuth & Permissions page, reinstall, and copy the new token.",
            .unexpectedWriteScopes: "This token can post or change things in Slack. Remove those permissions from the app (keep only reading and marking read), reinstall, and try again.",
            .keychainDenied: "macOS didn't let Nostromo save to the Keychain. Try again and choose Allow.",
            .unsupportedHost: "Slack can only be connected on a Mac.",
            .network: "Couldn't reach Slack. Check the connection and try again.",
        ]
        for reason in SlackRefusal.allCases {
            var m = connectModel(user: userToken, app: appToken)
            _ = m.beginConnect()
            XCTAssertFalse(m.apply(refused(reason)), "\(reason)")
            XCTAssertEqual(m.message, words[reason] ?? "Couldn't connect Slack.", "\(reason)")
            XCTAssertEqual(FredSlackConnectModel.refusalWords(reason), words[reason] ?? "Couldn't connect Slack.", "\(reason)")
            XCTAssertEqual(m.userToken, userToken, "the pasted token stays for another try")
            XCTAssertFalse(m.isConnecting)
            XCTAssertTrue(m.canConnect)
        }
    }

    func testARefusalWithNoReasonStillSaysItCouldNotConnect() {
        var m = connectModel(user: userToken)
        _ = m.beginConnect()
        XCTAssertFalse(m.apply(refused(nil)))
        XCTAssertEqual(m.message, "Couldn't connect Slack.")
    }

    func testEditingAfterARefusalTakesItsWordsAway() {
        var m = connectModel(user: userToken)
        _ = m.beginConnect()
        _ = m.apply(refused(.authFailed))
        XCTAssertNotNil(m.message)
        m.noteEdited()
        XCTAssertNil(m.message)
    }

    // MARK: - Secrets never show in a printed form

    func testTheModelNeverPrintsItsTokens() {
        var m = connectModel(user: userToken, app: appToken)
        var all = [String(describing: m), "\(m)", String(reflecting: m)]
        var dumped = ""
        dump(m, to: &dumped)
        all.append(dumped)
        _ = m.beginConnect()
        all.append(String(describing: m))
        var dumpedConnecting = ""
        dump(m, to: &dumpedConnecting)
        all.append(dumpedConnecting)
        _ = m.apply(refused(.authFailed))
        all.append("\(m)")
        for text in all {
            XCTAssertFalse(text.contains("FAKE-0000"), text)
            XCTAssertFalse(text.contains("xoxp-"), text)
            XCTAssertFalse(text.contains("xapp-"), text)
        }
    }

    // MARK: - The sheet itself

    private final class Fake {
        var signIns: [(user: String, app: String?, done: (SlackResult) -> Void)] = []
        var opened: [URL] = []
        var signOuts = 0
        var actions: FredSlackActions {
            FredSlackActions(
                signIn: { user, app, done in self.signIns.append((user, app, done)) },
                signOut: { _ in self.signOuts += 1 },
                openURL: { self.opened.append($0) })
        }
    }

    /// A clock the tests advance: `schedule` keeps what the sheet asked to run later.
    private final class FakeClock {
        var pending: [(seconds: TimeInterval, fire: () -> Void)] = []
        func schedule(_ seconds: TimeInterval, _ fire: @escaping () -> Void) { pending.append((seconds, fire)) }
        func fireAll() { let due = pending; pending = []; due.forEach { $0.fire() } }
    }

    private let fake = Fake()
    private let clock = FakeClock()
    private var closed = 0
    private var windows: [NSWindow] = []

    override func tearDown() {
        for w in windows { w.contentView = nil; w.close() }
        windows = []
        super.tearDown()
    }

    /// The sheet's window parked offscreen, so an event can be "in" it.
    /// `onScreen` puts it where a screen shows it: macOS clears the Return key equivalent of buttons in a
    /// window parked at (-30000, -30000), so a real Return needs a window that is genuinely on screen.
    private func makeSheet(voiceOver: Bool = false, actions: FredSlackActions? = nil,
                           onScreen: Bool = false) -> FredSlackConnectController {
        let gate = PersonGate(voiceOverEnabled: { voiceOver }, allowsSynthetic: { false })
        let c = FredSlackConnectController(actions: actions ?? fake.actions, gate: gate, schedule: clock.schedule)
        c.onClose = { [unowned self] in self.closed += 1 }
        c.window.setFrameOrigin(onScreen ? NSPoint(x: 100, y: 100) : NSPoint(x: -30000, y: -30000))
        if onScreen { c.window.makeKeyAndOrderFront(nil) } else { c.window.orderFrontRegardless() }
        windows.append(c.window)
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))
        return c
    }

    /// A person clicks Connect (AppKit's `mouseDown` blocks until the mouse-up, so the event is stood in for).
    private func personClicksConnect(_ c: FredSlackConnectController) {
        let event = GestureFixtures.mouse(.leftMouseUp, in: c.window)
        c.connectButton.whileHandling(event) { c.connectButton.performClick(nil) }
    }

    /// Return through the window's key-equivalent path, the way AppKit delivers a key press.
    @discardableResult
    private func pressReturn(_ type: NSEvent.EventType = .keyDown, in c: FredSlackConnectController,
                             eventWindow: NSWindow? = nil,
                             timestamp: TimeInterval = ProcessInfo.processInfo.systemUptime) -> Bool {
        let event = GestureFixtures.key(type, in: eventWindow ?? c.window, characters: "\r", keyCode: 36,
                                        timestamp: timestamp)
        return c.window.performKeyEquivalent(with: event)
    }

    /// Another process presses Connect through Accessibility while a person's recent click is the current event.
    private func pressThroughAccessibility(_ c: FredSlackConnectController) {
        _ = NSApplication.shared
        NSApp.postEvent(GestureFixtures.mouse(.leftMouseUp, in: c.window), atStart: true)
        _ = NSApp.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 1), inMode: .default, dequeue: true)
        _ = c.connectButton.accessibilityPerformPress()
    }

    /// Fill both fields and click Connect as a person.
    private func connect(_ c: FredSlackConnectController, user: String? = nil, app: String = "") {
        enter(c, user: user ?? userToken, app: app)
        personClicksConnect(c)
    }

    private func enter(_ c: FredSlackConnectController, user: String, app: String = "") {
        c.userField.stringValue = user
        c.appField.stringValue = app
        c.fieldsChanged()
    }

    func testBothTokenFieldsAreSecureSoTheTokensAreNeverDrawn() {
        let c = makeSheet()
        let user: NSTextField = c.userField
        let app: NSTextField = c.appField
        XCTAssertTrue(user is NSSecureTextField)
        XCTAssertTrue(app is NSSecureTextField)
    }

    func testConnectIsDisabledUntilTheUserTokenStartsXoxp() {
        let c = makeSheet()
        XCTAssertFalse(c.connectButton.isEnabled)
        enter(c, user: "xoxb-FAKE-0000-bot")
        XCTAssertFalse(c.connectButton.isEnabled)
        enter(c, user: userToken)
        XCTAssertTrue(c.connectButton.isEnabled)
        enter(c, user: "")
        XCTAssertFalse(c.connectButton.isEnabled)
    }

    func testThereIsNoMessageAndNoSpinnerBeforeAnythingHappens() {
        let c = makeSheet()
        XCTAssertTrue(c.messageLabel.isHidden || c.messageLabel.stringValue.isEmpty)
        XCTAssertTrue(c.spinner.isHidden)
    }

    func testTheOpenSettingsButtonOpensSlacksAppsPage() {
        let c = makeSheet()
        c.openSettingsButton.performClick(nil)
        XCTAssertEqual(fake.opened, [URL(string: "https://api.slack.com/apps")!])
    }

    func testPressingConnectSendsTheTrimmedTokensAndShowsTheSpinnerUntilTheAnswer() throws {
        let c = makeSheet()
        enter(c, user: "  \(userToken)\n", app: " \(appToken) ")

        personClicksConnect(c)

        XCTAssertEqual(fake.signIns.count, 1)
        XCTAssertEqual(fake.signIns.first?.user, userToken)
        XCTAssertEqual(fake.signIns.first?.app, appToken)
        XCTAssertFalse(c.spinner.isHidden)
        XCTAssertFalse(c.connectButton.isEnabled, "no second request while one is out")
        XCTAssertEqual(closed, 0)
    }

    func testPressingConnectWithNoAppTokenSendsNone() {
        let c = makeSheet()
        enter(c, user: userToken)
        personClicksConnect(c)
        XCTAssertEqual(fake.signIns.count, 1)
        XCTAssertNil(fake.signIns.first?.app)
    }

    func testPressingConnectDoesNothingWhileConnectIsNotOffered() {
        let c = makeSheet()
        enter(c, user: "not-a-token")
        personClicksConnect(c)
        XCTAssertTrue(fake.signIns.isEmpty)
    }

    func testASuccessEmptiesBothFieldsForgetsTheTokensAndClosesTheSheetOnce() throws {
        let c = makeSheet()
        enter(c, user: userToken, app: appToken)
        personClicksConnect(c)

        try XCTUnwrap(fake.signIns.first).done(ok())

        XCTAssertEqual(c.userField.stringValue, "")
        XCTAssertEqual(c.appField.stringValue, "")
        XCTAssertEqual(c.model.userToken, "")
        XCTAssertEqual(c.model.appToken, "")
        XCTAssertEqual(closed, 1)
        XCTAssertTrue(c.spinner.isHidden)
    }

    func testARefusalKeepsTheSheetOpenShowsTheWordsAndKeepsTheFieldsForAnotherTry() throws {
        let words: [SlackRefusal: String] = [
            .badTokenFormat: "That doesn't look like a Slack token.",
            .authFailed: "Slack didn't accept that token.",
            .missingScopes: "The app is missing permissions. Add them in the app's OAuth & Permissions page, reinstall, and copy the new token.",
            .unexpectedWriteScopes: "This token can post or change things in Slack. Remove those permissions from the app (keep only reading and marking read), reinstall, and try again.",
            .keychainDenied: "macOS didn't let Nostromo save to the Keychain. Try again and choose Allow.",
            .unsupportedHost: "Slack can only be connected on a Mac.",
            .network: "Couldn't reach Slack. Check the connection and try again.",
        ]
        for reason in SlackRefusal.allCases {
            let local = Fake()
            let c = makeSheet(actions: local.actions)
            var closes = 0
            c.onClose = { closes += 1 }
            enter(c, user: userToken, app: appToken)
            personClicksConnect(c)

            try XCTUnwrap(local.signIns.first).done(refused(reason))

            XCTAssertEqual(c.messageLabel.stringValue, words[reason] ?? "Couldn't connect Slack.", "\(reason)")
            XCTAssertFalse(c.messageLabel.isHidden, "\(reason)")
            XCTAssertEqual(closes, 0, "\(reason): the sheet stays")
            XCTAssertEqual(c.userField.stringValue, userToken, "\(reason)")
            XCTAssertEqual(c.appField.stringValue, appToken, "\(reason)")
            XCTAssertTrue(c.spinner.isHidden, "\(reason)")
            XCTAssertTrue(c.connectButton.isEnabled, "\(reason): can try again")
        }
    }

    func testEditingAfterARefusalClearsTheMessage() throws {
        let c = makeSheet()
        enter(c, user: userToken)
        personClicksConnect(c)
        try XCTUnwrap(fake.signIns.first).done(refused(.authFailed))
        XCTAssertFalse(c.messageLabel.stringValue.isEmpty)

        enter(c, user: userToken + "x")

        XCTAssertTrue(c.messageLabel.isHidden || c.messageLabel.stringValue.isEmpty)
    }

    // MARK: - Only a person sends the tokens

    func testAnAccessibilityPressWithVoiceOverOffSendsNothingEvenRightAfterAPersonsClick() {
        let c = makeSheet(voiceOver: false)
        enter(c, user: userToken, app: appToken)

        pressThroughAccessibility(c)

        XCTAssertTrue(fake.signIns.isEmpty, "no person gate on Connect: an Accessibility press sent the tokens")
        XCTAssertFalse(c.model.isConnecting)
        XCTAssertEqual(c.messageLabel.stringValue, FredSlackConnectModel.gateWords)
    }

    func testAnAccessibilityPressWithVoiceOverOnSendsTheTokens() {
        let c = makeSheet(voiceOver: true)
        enter(c, user: userToken, app: appToken)

        pressThroughAccessibility(c)

        XCTAssertEqual(fake.signIns.count, 1)
    }

    func testAPersonsClickOnConnectSendsTheTokens() {
        let c = makeSheet()
        connect(c, app: appToken)
        XCTAssertEqual(fake.signIns.count, 1)
        XCTAssertEqual(fake.signIns.first?.user, userToken)
    }

    func testConnectIsTheReturnKeyButton() {
        // Independent of any window position: the window is never ordered in.
        let c = FredSlackConnectController(actions: fake.actions, gate: PersonGate(), schedule: clock.schedule)
        XCTAssertEqual(c.connectButton.keyEquivalent, "\r")
    }

    func testAPersonsReturnKeySendsTheTokens() {
        let c = makeSheet(onScreen: true)
        enter(c, user: userToken)
        XCTAssertTrue(c.window.defaultButtonCell === c.connectButton.cell, "Connect is the window's Return button")

        XCTAssertTrue(pressReturn(in: c))

        XCTAssertEqual(fake.signIns.count, 1)
        XCTAssertEqual(fake.signIns.first?.user, userToken)
    }

    func testAStaleReturnSendsNothing() {
        let c = makeSheet(onScreen: true)
        enter(c, user: userToken)
        pressReturn(in: c, timestamp: ProcessInfo.processInfo.systemUptime - 5)
        XCTAssertTrue(fake.signIns.isEmpty)
    }

    func testAReturnKeyUpSendsNothing() {
        let c = makeSheet(onScreen: true)
        enter(c, user: userToken)
        pressReturn(.keyUp, in: c)
        XCTAssertTrue(fake.signIns.isEmpty)
    }

    func testAReturnFromAnotherWindowSendsNothing() {
        let c = makeSheet(onScreen: true)
        enter(c, user: userToken)
        let other = GestureFixtures.offscreenWindow()
        windows.append(other)
        pressReturn(in: c, eventWindow: other)
        XCTAssertTrue(fake.signIns.isEmpty)
    }

    func testAProgrammaticClickSendsNothingEvenWhenAFreshClickIsCurrent() {
        let c = makeSheet()
        enter(c, user: userToken)
        _ = NSApplication.shared
        NSApp.postEvent(GestureFixtures.mouse(.leftMouseUp, in: c.window), atStart: true)
        _ = NSApp.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 1), inMode: .default, dequeue: true)

        c.connectButton.performClick(nil)

        XCTAssertTrue(fake.signIns.isEmpty, "no person gate on Connect: a programmatic click sent the tokens")
    }

    func testAnAppControlClickSendsNothing() throws {
        let c = makeSheet(voiceOver: true)
        enter(c, user: userToken)
        let marked = try GestureFixtures.marked(GestureFixtures.mouse(.leftMouseUp, in: c.window))
        c.connectButton.whileHandling(marked) { c.connectButton.performClick(nil) }
        XCTAssertTrue(fake.signIns.isEmpty)
    }

    func testARefusedPressDoesNotStopAPersonsNextClick() {
        let c = makeSheet()
        enter(c, user: userToken)
        c.connectButton.performClick(nil)
        XCTAssertTrue(fake.signIns.isEmpty)
        personClicksConnect(c)
        XCTAssertEqual(fake.signIns.count, 1)
        XCTAssertNotEqual(c.messageLabel.stringValue, FredSlackConnectModel.gateWords)
    }

    // MARK: - Cancel and the wait

    func testCancelIsDisabledWhileASignInIsOutAndDoesNothing() throws {
        let c = makeSheet()
        connect(c)

        XCTAssertFalse(c.cancelButton.isEnabled, "Cancel enabled while connecting: a late ok would leave the daemon signed in")
        c.cancelPressed()
        XCTAssertEqual(closed, 0)

        try XCTUnwrap(fake.signIns.first).done(ok())
        XCTAssertEqual(closed, 1)
    }

    func testCancelIsBackAfterARefusal() throws {
        let c = makeSheet()
        connect(c)
        try XCTUnwrap(fake.signIns.first).done(refused(.authFailed))
        XCTAssertTrue(c.cancelButton.isEnabled)
    }

    func testWithNoAnswerInTimeTheSheetSaysItCouldNotTellAndOffersClose() throws {
        let c = makeSheet()
        connect(c, app: appToken)
        XCTAssertEqual(clock.pending.map { $0.seconds }, [FredSlackConnectModel.answerTimeout])

        clock.fireAll()

        XCTAssertEqual(c.messageLabel.stringValue, "Couldn't tell whether Slack connected. Close this and check the Slack tab.")
        XCTAssertTrue(c.spinner.isHidden)
        XCTAssertEqual(c.cancelButton.title, "Close")
        XCTAssertTrue(c.cancelButton.isEnabled)
        XCTAssertFalse(c.connectButton.isEnabled, "no second request while the first may still land")

        c.cancelPressed()
        XCTAssertEqual(closed, 1)
        XCTAssertEqual(c.userField.stringValue, "")
        XCTAssertEqual(c.model.userToken, "")
        // The answer arriving after Close changes nothing.
        try XCTUnwrap(fake.signIns.first).done(ok())
        XCTAssertEqual(closed, 1)
    }

    func testAnAnswerBeforeTheTimeoutMakesTheTimeoutDoNothing() throws {
        let c = makeSheet()
        connect(c)
        try XCTUnwrap(fake.signIns.first).done(refused(.network))

        clock.fireAll()

        XCTAssertEqual(c.messageLabel.stringValue, FredSlackConnectModel.refusalWords(.network))
        XCTAssertEqual(c.cancelButton.title, "Cancel")
    }

    func testALateOkAfterTheTimeoutStillClosesTheSheet() throws {
        let c = makeSheet()
        connect(c)
        clock.fireAll()
        try XCTUnwrap(fake.signIns.first).done(ok())
        XCTAssertEqual(closed, 1)
    }

    // MARK: - After a refusal

    func testClosingTheSheetAfterARefusalWipesTheTokensThatStayedForTheRetry() throws {
        let c = makeSheet()
        connect(c, app: appToken)
        try XCTUnwrap(fake.signIns.first).done(refused(.authFailed))
        XCTAssertEqual(c.userField.stringValue, userToken, "kept for a retry")

        c.cancelPressed()

        XCTAssertEqual(c.userField.stringValue, "")
        XCTAssertEqual(c.appField.stringValue, "")
        XCTAssertEqual(c.model.userToken, "")
        XCTAssertEqual(c.model.appToken, "")
    }

    func testTheSheetWindowIsNotRestorable() {
        XCTAssertFalse(makeSheet().window.isRestorable)
    }

    func testCancelClearsTheFieldsAndTheModelClosesAndSendsNothing() {
        let c = makeSheet()
        enter(c, user: userToken, app: appToken)

        c.cancelPressed()

        XCTAssertEqual(c.userField.stringValue, "")
        XCTAssertEqual(c.appField.stringValue, "")
        XCTAssertEqual(c.model.userToken, "")
        XCTAssertEqual(c.model.appToken, "")
        XCTAssertEqual(closed, 1)
        XCTAssertTrue(fake.signIns.isEmpty, "cancel never sends")
    }

    // MARK: - Nothing logs the tokens

    /// A source scan: the only evidence that no log call carries a token field would otherwise be reading
    /// the code. Every Swift file that handles the tokens is checked line by line.
    func testNoLoggingCallMentionsTheTokenFields() throws {
        let root = URL(fileURLWithPath: #filePath)   // …/macOS/NostromoTests/FredSlackConnectSheetTests.swift
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        var files: [URL] = []
        for dir in ["macOS/Nostromo", "Shared/NostromoKit/Sources"] {
            let base = root.appendingPathComponent(dir)
            let walker = try XCTUnwrap(FileManager.default.enumerator(at: base, includingPropertiesForKeys: nil))
            for case let url as URL in walker where url.pathExtension == "swift" { files.append(url) }
        }
        let logging = try NSRegularExpression(
            pattern: #"\b(log|logger|os_log|NSLog|print|debugPrint|dump|Logger)\b\s*[.(]|\blog\.[a-z]+\("#)
        let tokens = try NSRegularExpression(pattern: #"userToken|appToken|userField|appField|xoxp-|xapp-"#)
        var handled = 0
        var offenders: [String] = []
        for file in files {
            let text = try String(contentsOf: file, encoding: .utf8)
            guard tokens.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) != nil else { continue }
            handled += 1
            for (n, line) in text.components(separatedBy: "\n").enumerated() {
                let trimmed = line.trimmingCharacters(in: .whitespaces)
                if trimmed.hasPrefix("//") { continue }
                let range = NSRange(line.startIndex..., in: line)
                if logging.firstMatch(in: line, range: range) != nil, tokens.firstMatch(in: line, range: range) != nil {
                    offenders.append("\(file.lastPathComponent):\(n + 1): \(trimmed)")
                }
            }
        }
        XCTAssertGreaterThanOrEqual(handled, 3, "the scan found no files that handle the tokens: is it looking in the right place?")
        XCTAssertEqual(offenders, [])
    }
}
