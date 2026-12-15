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

final class FredSlackConnectSheetTests: XCTestCase {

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
                       "Fred will be able to: read your channels, direct messages and threads; mark conversations read when you choose. Fred cannot post, react, upload or change anything else in Slack.")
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

    private let fake = Fake()
    private var closed = 0

    private func makeSheet() -> FredSlackConnectController {
        let c = FredSlackConnectController(actions: fake.actions)
        c.onClose = { [unowned self] in self.closed += 1 }
        return c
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

        c.connectPressed()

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
        c.connectPressed()
        XCTAssertEqual(fake.signIns.count, 1)
        XCTAssertNil(fake.signIns.first?.app)
    }

    func testPressingConnectDoesNothingWhileConnectIsNotOffered() {
        let c = makeSheet()
        enter(c, user: "not-a-token")
        c.connectPressed()
        XCTAssertTrue(fake.signIns.isEmpty)
    }

    func testASuccessEmptiesBothFieldsForgetsTheTokensAndClosesTheSheetOnce() throws {
        let c = makeSheet()
        enter(c, user: userToken, app: appToken)
        c.connectPressed()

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
            let c = FredSlackConnectController(actions: local.actions)
            var closes = 0
            c.onClose = { closes += 1 }
            enter(c, user: userToken, app: appToken)
            c.connectPressed()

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
        c.connectPressed()
        try XCTUnwrap(fake.signIns.first).done(refused(.authFailed))
        XCTAssertFalse(c.messageLabel.stringValue.isEmpty)

        enter(c, user: userToken + "x")

        XCTAssertTrue(c.messageLabel.isHidden || c.messageLabel.stringValue.isEmpty)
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
}
