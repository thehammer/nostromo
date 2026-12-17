import AppKit
import NostromoKit

// MARK: - Model (pure)

/// The Connect Slack sheet's state: the two pasted tokens, whether Connect is offered, and what the daemon's
/// answer means. Pure, so validation, the refusal words and the clearing of the tokens are testable
/// without a window. The tokens are secrets: this type's `description` and mirror never show them.
struct FredSlackConnectModel: CustomStringConvertible, CustomDebugStringConvertible, CustomReflectable {

    static let title = "Connect Slack"
    /// S1's scopes: reading and marking read. S2 changes this text.
    static let explanation = "Fred will be able to: read your channels, direct messages and threads; mark conversations "
        + "read when you choose, if the app has that permission. Fred cannot post, react, upload or change anything else in Slack."
    static let appSettingsStep = "1. Open your Slack app's settings"
    static let userTokenStep = "2. Install App → copy the User OAuth Token (starts xoxp-)"
    static let appTokenStep = "3. Basic Information → App-Level Tokens → copy the token with connections:write (starts xapp-)"
    static let userTokenLabel = "User OAuth Token"
    static let appTokenLabel = "App-Level Token"
    static let appTokenHelp = "Needed for live updates. Without it Fred checks every minute."
    static let appSettingsURL = URL(string: "https://api.slack.com/apps")!
    static let userTokenPrefix = "xoxp-"
    /// How long the sheet waits for the daemon's answer before it says it could not tell.
    static let answerTimeout: TimeInterval = 30
    static let gateWords = "Click Connect (or press Return) yourself to send the tokens."
    static let unknownWords = "Couldn't tell whether Slack connected. Close this and check the Slack tab."

    enum Phase: Equatable {
        case editing
        case connecting
        case refused(SlackRefusal)
        /// No answer in time: the daemon may still connect.
        case unknown
    }

    var userToken = ""
    var appToken = ""
    private(set) var phase: Phase = .editing

    var description: String { "FredSlackConnectModel(redacted)" }
    var debugDescription: String { description }
    var customMirror: Mirror { Mirror(self, children: [], displayStyle: .struct) }

    /// A pasted token often carries a trailing newline or space.
    private static func trimmed(_ text: String) -> String { text.trimmingCharacters(in: .whitespacesAndNewlines) }

    /// Connect is offered once the user token starts `xoxp-`, and not while a request is out.
    var canConnect: Bool { phase != .connecting && phase != .unknown && Self.trimmed(userToken).hasPrefix(Self.userTokenPrefix) }

    var isConnecting: Bool { phase == .connecting }

    /// The fields and Connect are locked while a request is out and after it went unanswered.
    var locksFields: Bool { phase == .connecting || phase == .unknown }

    /// Cancel is not offered while a request is out: a late `ok` would leave the daemon signed in.
    var canCancel: Bool { phase != .connecting }

    /// What the button that closes the sheet says.
    var closeTitle: String { phase == .unknown ? "Close" : "Cancel" }

    /// The words under the fields after a refusal; nil otherwise.
    var message: String? {
        switch phase {
        case .refused(let reason): return Self.refusalWords(reason)
        case .unknown: return Self.unknownWords
        case .editing, .connecting: return nil
        }
    }

    /// The wait for an answer ran out.
    mutating func timeOut() {
        if phase == .connecting { phase = .unknown }
    }

    /// Press Connect: the tokens to send (the app token only when one was pasted), or nil when Connect is
    /// not offered. The sheet shows its spinner from here until `apply`.
    mutating func beginConnect() -> (userToken: String, appToken: String?)? {
        guard canConnect else { return nil }
        phase = .connecting
        let app = Self.trimmed(appToken)
        return (Self.trimmed(userToken), app.isEmpty ? nil : app)
    }

    /// The daemon's answer. On success the tokens are dropped and the sheet closes (true); on a refusal
    /// the sheet stays, with the words for the reason.
    mutating func apply(_ result: SlackResult) -> Bool {
        if result.ok {
            clear()
            return true
        }
        phase = .refused(result.reason ?? .other)
        return false
    }

    /// Forget both tokens (success, cancel, or the sheet closing).
    mutating func clear() {
        userToken = ""
        appToken = ""
        phase = .editing
    }

    /// Editing after a refusal takes the refusal's words away.
    mutating func noteEdited() {
        if case .refused = phase { phase = .editing }
    }

    static func refusalWords(_ reason: SlackRefusal) -> String {
        switch reason {
        case .badTokenFormat: return "That doesn't look like a Slack token."
        case .authFailed: return "Slack didn't accept that token."
        case .missingScopes:
            return "The app is missing permissions. Add them in the app's OAuth & Permissions page, reinstall, and copy the new token."
        case .unexpectedWriteScopes:
            return "This token can post or change things in Slack. Remove those permissions from the app (keep only reading and "
                + "marking read), reinstall, and try again."
        case .keychainDenied: return "macOS didn't let Nostromo save to the Keychain. Try again and choose Allow."
        case .unsupportedHost: return "Slack can only be connected on a Mac."
        case .network: return "Couldn't reach Slack. Check the connection and try again."
        case .notOperatorApp, .notSignedIn, .keychainUnavailable, .rateLimited, .beyondNewest, .notFound,
             .markReadUnavailable, .markReadOlder, .other:
            return "Couldn't connect Slack."
        }
    }
}

// MARK: - The sheet

/// The modal sheet on the Fred window. Owns the model and the two secure fields; closing it by any route
/// clears both fields and the model.
final class FredSlackConnectController: NSObject, NSTextFieldDelegate {

    private(set) var model = FredSlackConnectModel()

    let window: NSWindow
    let userField = NSSecureTextField(frame: .zero)
    let appField = NSSecureTextField(frame: .zero)
    let connectButton = PersonPressButton(title: "Connect", target: nil, action: nil)
    let cancelButton = NSButton(title: "Cancel", target: nil, action: nil)
    let openSettingsButton = NSButton(title: FredSlackConnectModel.appSettingsStep, target: nil, action: nil)
    let messageLabel = NSTextField(wrappingLabelWithString: "")
    let spinner = NSProgressIndicator()

    private let actions: FredSlackActions
    private let gate: PersonGate
    /// Runs `fire` after `seconds` on the main thread. Tests replace it with a clock they advance.
    private let schedule: (_ seconds: TimeInterval, _ fire: @escaping () -> Void) -> Void
    private var attempt = 0
    private var isClosed = false
    /// Set when Connect was pressed by something other than a person.
    private var gateNotice: String?
    /// Called when the sheet closes (success or cancel); the presenter ends the sheet.
    var onClose: (() -> Void)?

    init(actions: FredSlackActions, gate: PersonGate = PersonGate(),
         schedule: @escaping (TimeInterval, @escaping () -> Void) -> Void = { seconds, fire in
             DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: fire)
         }) {
        self.actions = actions
        self.gate = gate
        self.schedule = schedule
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 480, height: 420),
                          styleMask: [.titled], backing: .buffered, defer: true)
        super.init()
        window.title = FredSlackConnectModel.title
        window.isReleasedWhenClosed = false
        window.isRestorable = false
        buildContent()
        refresh()
    }

    // MARK: Actions

    /// The user typed or pasted in a field.
    func fieldsChanged() {
        model.userToken = userField.stringValue
        model.appToken = appField.stringValue
        model.noteEdited()
        gateNotice = nil
        refresh()
    }

    func controlTextDidChange(_ obj: Notification) { fieldsChanged() }

    @objc func connectPressed() {
        // Only a person sends the tokens: a click, or Return (a key event on the button). An Accessibility
        // press with VoiceOver off, and a programmatic click, send nothing.
        guard gate.permit(button: connectButton) != nil else {
            gateNotice = FredSlackConnectModel.gateWords
            refresh()
            return
        }
        gateNotice = nil
        model.userToken = userField.stringValue
        model.appToken = appField.stringValue
        guard let tokens = model.beginConnect() else { return }
        attempt += 1
        let mine = attempt
        refresh()
        schedule(FredSlackConnectModel.answerTimeout) { [weak self] in
            guard let self, !self.isClosed, self.attempt == mine else { return }
            self.model.timeOut()
            self.refresh()
        }
        actions.signIn(tokens.userToken, tokens.appToken) { [weak self] result in
            // After Close the sheet has forgotten the tokens: the daemon's state shows the outcome.
            guard let self, !self.isClosed, self.attempt == mine else { return }
            if self.model.apply(result) {
                self.close()
            } else {
                self.refresh()
            }
        }
    }

    @objc func cancelPressed() {
        guard model.canCancel else { return }
        close()
    }

    @objc private func openSettingsPressed() { actions.openURL(FredSlackConnectModel.appSettingsURL) }

    /// Clear the fields and the model, then tell the presenter.
    private func close() {
        isClosed = true
        userField.stringValue = ""
        appField.stringValue = ""
        model.clear()
        refresh()
        onClose?()
    }

    // MARK: View

    private func refresh() {
        connectButton.isEnabled = model.canConnect
        userField.isEnabled = !model.locksFields
        appField.isEnabled = !model.locksFields
        cancelButton.isEnabled = model.canCancel
        cancelButton.title = model.closeTitle
        spinner.isHidden = !model.isConnecting
        if model.isConnecting { spinner.startAnimation(nil) } else { spinner.stopAnimation(nil) }
        let words = model.message ?? gateNotice
        messageLabel.stringValue = words ?? ""
        messageLabel.isHidden = words == nil
        messageLabel.setAccessibilityLabel(words)
    }

    private func label(_ text: String, size: CGFloat = 12, muted: Bool = false, wraps: Bool = true) -> NSTextField {
        let l = wraps ? NSTextField(wrappingLabelWithString: text) : NSTextField(labelWithString: text)
        l.font = .systemFont(ofSize: size)
        l.textColor = muted ? .secondaryLabelColor : .labelColor
        return l
    }

    private func buildContent() {
        let titleLabel = label(FredSlackConnectModel.title, size: 15)
        titleLabel.font = .systemFont(ofSize: 15, weight: .semibold)
        titleLabel.setAccessibilityIdentifier("fred.slack.sheet.title")

        let explanation = label(FredSlackConnectModel.explanation)
        explanation.setAccessibilityIdentifier("fred.slack.sheet.explanation")

        openSettingsButton.bezelStyle = .inline
        openSettingsButton.target = self
        openSettingsButton.action = #selector(openSettingsPressed)
        openSettingsButton.setAccessibilityIdentifier("fred.slack.sheet.open-settings")
        let step2 = label(FredSlackConnectModel.userTokenStep)
        let step3 = label(FredSlackConnectModel.appTokenStep)
        step2.setAccessibilityIdentifier("fred.slack.sheet.step2")
        step3.setAccessibilityIdentifier("fred.slack.sheet.step3")

        userField.placeholderString = "xoxp-…"
        userField.delegate = self
        userField.setAccessibilityIdentifier("fred.slack.sheet.user-token")
        userField.setAccessibilityLabel(FredSlackConnectModel.userTokenLabel)
        appField.placeholderString = "xapp-… (optional)"
        appField.delegate = self
        appField.setAccessibilityIdentifier("fred.slack.sheet.app-token")
        appField.setAccessibilityLabel(FredSlackConnectModel.appTokenLabel)
        let appHelp = label(FredSlackConnectModel.appTokenHelp, size: 11, muted: true)
        appHelp.setAccessibilityIdentifier("fred.slack.sheet.app-token-help")

        messageLabel.font = .systemFont(ofSize: 12)
        messageLabel.textColor = .systemRed
        messageLabel.setAccessibilityIdentifier("fred.slack.sheet.message")

        spinner.style = .spinning
        spinner.controlSize = .small
        spinner.isIndeterminate = true
        spinner.setAccessibilityIdentifier("fred.slack.sheet.spinner")

        cancelButton.target = self
        cancelButton.action = #selector(cancelPressed)
        cancelButton.keyEquivalent = "\u{1b}"
        cancelButton.setAccessibilityIdentifier("fred.slack.sheet.cancel")
        connectButton.target = self
        connectButton.action = #selector(connectPressed)
        connectButton.keyEquivalent = "\r"
        connectButton.setAccessibilityIdentifier("fred.slack.sheet.connect")

        let buttons = NSStackView(views: [spinner, cancelButton, connectButton])
        buttons.orientation = .horizontal
        buttons.spacing = 8

        let stack = NSStackView(views: [
            titleLabel, explanation, openSettingsButton, step2, step3,
            label(FredSlackConnectModel.userTokenLabel, size: 11, muted: true), userField,
            label(FredSlackConnectModel.appTokenLabel, size: 11, muted: true), appField, appHelp,
            messageLabel, buttons,
        ])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 8
        stack.edgeInsets = NSEdgeInsets(top: 20, left: 20, bottom: 20, right: 20)
        stack.translatesAutoresizingMaskIntoConstraints = false

        let content = NSView(frame: NSRect(x: 0, y: 0, width: 480, height: 420))
        content.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            stack.topAnchor.constraint(equalTo: content.topAnchor),
            stack.bottomAnchor.constraint(lessThanOrEqualTo: content.bottomAnchor),
            userField.widthAnchor.constraint(equalToConstant: 440),
            appField.widthAnchor.constraint(equalToConstant: 440),
            explanation.widthAnchor.constraint(equalToConstant: 440),
            step3.widthAnchor.constraint(equalToConstant: 440),
            messageLabel.widthAnchor.constraint(equalToConstant: 440),
        ])
        window.contentView = content
    }
}
