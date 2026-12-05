import AppKit
import Combine

/// What `CommandOfferStore.changes` announces.
enum CommandOfferChange: Equatable {
    /// The offers of focus `tag` changed.
    case offers(tag: String)
    /// Every offer was dropped (the daemon connection went away).
    case reset
    /// The operator switch, or whether offers can be used at all, changed: every card redraws.
    case availability
}

/// Every command an agent has offered, per focus, as the daemon last said (`docs/terminal.md` "Offered
/// commands"), and the operator's switch for them.
///
/// - Memory only; nothing is written anywhere or logged (a command is text an agent wrote). The switch is the
///   one thing that persists (`UserDefaults`): "Let Agents Offer Commands to Run", on by default.
/// - A `command_offers` frame is a focus's whole list: it replaces what is held for that focus.
/// - Dropped when the daemon connection drops; the daemon sends every focus's list again after the next
///   subscribe, and the switch is sent again then too (`resendEnabled`).
/// - The one-second render guard (PRD 22): a run gesture does nothing in the first second a card is on screen.
///   Besides each card's own clock, `guardRestartedAt` restarts it for every card when offers are switched
///   back on and when the app reconnects.
///
/// Main thread only (fed from `AppStore.handle`, read by views).
final class CommandOfferStore {
    static let shared = CommandOfferStore()

    /// UserDefaults key of the switch (registered default `true`).
    static let enabledKey = "nostromo.commandOffers.enabled"
    /// The render guard: how long a card must have been on screen before a gesture counts.
    static let renderGuardInterval: TimeInterval = 1

    let changes = PassthroughSubject<CommandOfferChange, Never>()

    /// Sends one frame to the daemon (`AppStore` points it at the client; dropped when not connected).
    var transport: (CommandOffersClientMessage) -> Void

    /// Whether the connected daemon advertised `command_offers_v1` (`AppStore` points it at the client). Without
    /// it no offer is shown or run: an older daemon would run a start's `script` as typed text.
    var featureAdvertised: () -> Bool = { true }

    /// The operator's switch.
    private(set) var isEnabled: Bool
    private(set) var isConnected = true
    /// When every card's one-second guard last restarted (offers switched on again, or reconnected).
    private(set) var guardRestartedAt: Date?

    private var lists: [String: [CommandOffer]] = [:]
    /// Offers whose start was lost with the connection (the command may have started), by focus and call. Kept
    /// here, not in a card view, so a card rebuilt for the same offer still refuses a second start. Memory only.
    private var lostStarts = Set<String>()
    private let defaults: UserDefaults
    private let now: () -> Date

    init(transport: @escaping (CommandOffersClientMessage) -> Void = { _ in },
         defaults: UserDefaults = .standard, now: @escaping () -> Date = Date.init) {
        self.transport = transport
        self.defaults = defaults
        self.now = now
        defaults.register(defaults: [Self.enabledKey: true])
        self.isEnabled = defaults.bool(forKey: Self.enabledKey)
    }

    // MARK: - Reading

    func offers(forTag tag: String) -> [CommandOffer] { lists[tag] ?? [] }

    /// The offer the call `toolUseId` made in focus `tag`, if the daemon told this app about it and the daemon
    /// supports offers.
    func offer(forTag tag: String, toolUseId: String) -> CommandOffer? {
        guard featureAdvertised() else { return nil }
        return lists[tag]?.first { $0.toolUseId == toolUseId }
    }

    /// Whether a card may offer a run control at all: connected, a daemon that knows offers, switch on.
    var canRun: Bool { isConnected && isEnabled && featureAdvertised() }

    /// The state a card shows for `offer`: the switch off shows `disabled` whatever the daemon last said.
    func effectiveState(of offer: CommandOffer) -> CommandOfferState {
        isEnabled ? offer.state : .disabled
    }

    /// The start of the offer the call `toolUseId` made in focus `tag` was lost with the connection.
    func markStartLost(forTag tag: String, toolUseId: String) { lostStarts.insert("\(tag)\u{0}\(toolUseId)") }

    func isStartLost(forTag tag: String, toolUseId: String) -> Bool { lostStarts.contains("\(tag)\u{0}\(toolUseId)") }

    /// Whether a card first on screen at `appearedAt` is past its one-second guard.
    func renderGuardPassed(appearedAt: Date?) -> Bool {
        guard let appearedAt else { return false }
        let start = max(appearedAt, guardRestartedAt ?? appearedAt)
        return now().timeIntervalSince(start) >= Self.renderGuardInterval
    }

    // MARK: - Frames

    func ingest(_ frame: CommandOffersFrame) {
        if frame.offers.isEmpty { lists.removeValue(forKey: frame.tag) } else { lists[frame.tag] = frame.offers }
        changes.send(.offers(tag: frame.tag))
    }

    // MARK: - Connection

    /// A dropped connection forgets every offer (the daemon sends them again on the next one); a new
    /// connection restarts every card's guard.
    func connectionChanged(_ connected: Bool) {
        isConnected = connected
        let hadOffers = !lists.isEmpty
        lists.removeAll()
        if connected { guardRestartedAt = now() }
        if hadOffers || !connected { changes.send(.reset) } else { changes.send(.availability) }
    }

    /// Right after a Subscribe that declared `command_offers_ui`: the daemon needs the switch again.
    func resendEnabled() {
        transport(.setEnabled(isEnabled))
    }

    // MARK: - The switch (the caller has passed the person-only gate)

    /// "Let Agents Offer Commands to Run": saved, sent to the daemon, and every card redraws. Turning it on
    /// again restarts every card's one-second guard.
    func setEnabled(_ on: Bool) {
        defaults.set(on, forKey: Self.enabledKey)
        let changed = on != isEnabled
        isEnabled = on
        if changed && on { guardRestartedAt = now() }
        transport(.setEnabled(on))
        if changed { changes.send(.availability) }
    }
}

/// What the Run Command sheet needs to review an offered command and run it: as offered (unedited) or as the
/// operator's own (edited). Taken when the gesture began; `sha256` is of exactly `command`.
struct CommandOfferReview: Equatable {
    let tag: String
    let offerId: String
    /// The `tool_use_id` of the offering call: where the result card sits.
    let toolUseId: String
    let agent: String
    let command: String
    let sha256: String
    /// The directory the offer runs in (the card said so).
    let cwd: String
}

/// Terminal ▸ Let Agents Offer Commands to Run: the switch, and only for a person's gesture (`RunCommandGate`):
/// a synthetic key or click does nothing and is reported to the daemon, so an agent that drives the app
/// cannot turn offers back on for the operator.
enum CommandOfferMenu {
    static let itemTitle = "Let Agents Offer Commands to Run"

    /// Sets the switch to `on` when `event` is a person's choice of the menu item. Returns whether it did.
    @discardableResult
    static func setEnabled(_ on: Bool, event: NSEvent?, control: NSView, store: CommandOfferStore = .shared,
                           gate: RunCommandGate = RunCommandGate()) -> Bool {
        guard gate.permit(.menu, event: event, control: control, fromMenu: true) else { return false }
        store.setEnabled(on)
        return true
    }
}
