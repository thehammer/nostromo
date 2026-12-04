import XCTest
import AppKit
import Combine

// Offered commands, the app's side of the state:
//
//   * `CommandOfferStore`: every command an agent offered, per focus, as the daemon last said, and the
//     operator's switch for them ("Let Agents Offer Commands to Run").
//   * `CommandOfferMenu`: that switch, changed only by a person's gesture.
//   * `RunCommandStore` as it serves offers: running an offer, running an edited offer, and where the result
//     card of such a run belongs.
//
// Contract in brief:
//   * A `command_offers` frame is a focus's whole list: it replaces what was held; an empty one clears it.
//     A dropped connection forgets every offer.
//   * Without a daemon that advertised `command_offers_v1` no offer is found and nothing can run.
//   * The switch is on by default, persists, goes to the daemon every time it is set and after every
//     subscribe; off, a live offer reads as disabled and nothing can run.
//   * A run gesture does nothing in the first second a card is on screen, and that second starts again for
//     every card when offers are switched back on and when the app reconnects.
//   * Only a person can flip the switch: a synthetic or stale event, or a press with VoiceOver off, changes
//     nothing, sends nothing but a refusal report.
//   * Running an offer is ONE `run_command_start` (offer source, no script). The result card sits under the
//     command card that offered it. Nothing here ever sends a start again by itself.

private final class OfferStoreFrames {
    var frames: [CommandOffersClientMessage] = []
}

private final class OfferStoreClock {
    /// 2026-12-02T15:04:05Z
    static let base = Date(timeIntervalSince1970: 1_796_223_845)
    var date = OfferStoreClock.base

    func at(_ seconds: TimeInterval) -> Date { OfferStoreClock.base.addingTimeInterval(seconds) }
}

final class CommandOfferStoreTests: MouseQueueTestCase {

    private var sent: OfferStoreFrames!
    private var clock: OfferStoreClock!
    private var suiteName: String!
    private var defaults: UserDefaults!
    private var store: CommandOfferStore!
    private var daemonAdvertisesOffers = true
    private var changes: [CommandOfferChange] = []
    private var cancellables: [AnyCancellable] = []

    override func setUp() {
        super.setUp()
        sent = OfferStoreFrames()
        clock = OfferStoreClock()
        suiteName = "CommandOfferStoreTests-\(UUID().uuidString)"
        defaults = UserDefaults(suiteName: suiteName)!
        defaults.removePersistentDomain(forName: suiteName)
        daemonAdvertisesOffers = true
        changes = []
        store = makeStore()
        cancellables = [store.changes.sink { [weak self] in self?.changes.append($0) }]
    }

    override func tearDown() {
        cancellables = []
        store = nil
        defaults.removePersistentDomain(forName: suiteName)
        defaults = nil
        super.tearDown()
    }

    /// A store on this test's isolated defaults whose daemon is `sent`. Another call is "the app launched again".
    private func makeStore() -> CommandOfferStore {
        let sent = self.sent!
        let clock = self.clock!
        let store = CommandOfferStore(transport: { sent.frames.append($0) }, defaults: defaults, now: { clock.date })
        store.featureAdvertised = { [unowned self] in self.daemonAdvertisesOffers }
        return store
    }

    // MARK: Builders

    private func offer(_ id: String, toolUseId: String? = nil, state: CommandOfferState = .live,
                       command: String = "git status") -> CommandOffer {
        CommandOffer(offerId: id, toolUseId: toolUseId ?? "toolu-\(id)", command: command, note: nil, agent: "cody",
                     cwd: "/tmp/proj", offeredAt: clock.date, runnableAfter: clock.date, expiresAt: nil, state: state)
    }

    private func ingest(_ tag: String, _ offers: CommandOffer...) {
        store.ingest(CommandOffersFrame(tag: tag, offers: offers))
    }

    // MARK: Offers per focus

    func testAnOfferIsFoundByTheToolUseIdOfTheCallThatMadeIt() {
        ingest("focus-1", offer("a"), offer("b"))

        XCTAssertEqual(store.offer(forTag: "focus-1", toolUseId: "toolu-a")?.offerId, "a")
        XCTAssertEqual(store.offer(forTag: "focus-1", toolUseId: "toolu-b")?.offerId, "b")
        XCTAssertEqual(store.offers(forTag: "focus-1").map(\.offerId), ["a", "b"])
    }

    func testAnOfferIsNotFoundForAnotherFocusOrAnUnknownToolUseId() {
        ingest("focus-1", offer("a"))

        XCTAssertNil(store.offer(forTag: "focus-2", toolUseId: "toolu-a"), "an offer belongs to its own focus")
        XCTAssertNil(store.offer(forTag: "focus-1", toolUseId: "toolu-nobody"))
        XCTAssertNil(store.offer(forTag: "never-seen", toolUseId: "toolu-a"))
    }

    func testASecondFrameReplacesTheFocusesWholeList() {
        ingest("focus-1", offer("a"), offer("b"), offer("c"))

        ingest("focus-1", offer("b"))

        XCTAssertEqual(store.offers(forTag: "focus-1").map(\.offerId), ["b"])
        XCTAssertNil(store.offer(forTag: "focus-1", toolUseId: "toolu-a"), "a dropped offer is gone, not kept")
        XCTAssertNil(store.offer(forTag: "focus-1", toolUseId: "toolu-c"))
        XCTAssertNotNil(store.offer(forTag: "focus-1", toolUseId: "toolu-b"))
    }

    func testAnOfferThatChangedStateIsReplacedByItsNewState() {
        ingest("focus-1", offer("a", state: .live))

        ingest("focus-1", offer("a", state: .expired))

        XCTAssertEqual(store.offer(forTag: "focus-1", toolUseId: "toolu-a")?.state, .expired)
    }

    func testAnEmptyFrameClearsTheFocus() {
        ingest("focus-1", offer("a"))

        ingest("focus-1")

        XCTAssertTrue(store.offers(forTag: "focus-1").isEmpty)
        XCTAssertNil(store.offer(forTag: "focus-1", toolUseId: "toolu-a"))
    }

    func testEachFocusKeepsItsOwnList() {
        ingest("focus-1", offer("a"))
        ingest("focus-2", offer("x"), offer("y"))

        ingest("focus-1")      // clears focus-1 only
        XCTAssertTrue(store.offers(forTag: "focus-1").isEmpty)
        XCTAssertEqual(store.offers(forTag: "focus-2").map(\.offerId), ["x", "y"])

        ingest("focus-2", offer("y"))
        ingest("focus-1", offer("a"))
        XCTAssertEqual(store.offers(forTag: "focus-1").map(\.offerId), ["a"])
        XCTAssertEqual(store.offers(forTag: "focus-2").map(\.offerId), ["y"])
    }

    func testAFrameAnnouncesTheFocusItChanged() {
        ingest("focus-1", offer("a"))
        ingest("focus-2", offer("x"))
        ingest("focus-1")

        XCTAssertEqual(changes, [.offers(tag: "focus-1"), .offers(tag: "focus-2"), .offers(tag: "focus-1")])
    }

    func testTheOfferKeepsEveryFieldTheDaemonSentIncludingItsCommandBytes() {
        let command = "git status\n    git log -3"
        store.ingest(CommandOffersFrame(tag: "focus-1", offers: [
            CommandOffer(offerId: "a", toolUseId: "toolu-a", command: command, note: "what changed", agent: "cody",
                         cwd: "/Users/example/Code/project", offeredAt: clock.at(0), runnableAfter: clock.at(1),
                         expiresAt: clock.at(3600), state: .live)]))

        let held = store.offer(forTag: "focus-1", toolUseId: "toolu-a")
        XCTAssertTrue(RunViews.sameBytes(held?.command ?? "", command))
        XCTAssertEqual(held?.note, "what changed")
        XCTAssertEqual(held?.agent, "cody")
        XCTAssertEqual(held?.cwd, "/Users/example/Code/project")
        XCTAssertEqual(held?.runnableAfter, clock.at(1))
    }

    // MARK: Connection

    func testALostConnectionForgetsEveryOfferAndAnnouncesIt() {
        ingest("focus-1", offer("a"))
        ingest("focus-2", offer("x"))
        changes.removeAll()

        store.connectionChanged(false)

        XCTAssertTrue(store.offers(forTag: "focus-1").isEmpty)
        XCTAssertTrue(store.offers(forTag: "focus-2").isEmpty)
        XCTAssertNil(store.offer(forTag: "focus-1", toolUseId: "toolu-a"))
        XCTAssertTrue(changes.contains(.reset), "\(changes)")
    }

    func testOffersComeBackWhenTheDaemonSendsThemAfterReconnecting() {
        ingest("focus-1", offer("a"))
        store.connectionChanged(false)
        store.connectionChanged(true)
        XCTAssertNil(store.offer(forTag: "focus-1", toolUseId: "toolu-a"), "reconnecting alone brings nothing back")

        ingest("focus-1", offer("a"))

        XCTAssertNotNil(store.offer(forTag: "focus-1", toolUseId: "toolu-a"))
    }

    func testNothingCanRunWhileDisconnectedAndItCanAgainOnceConnected() {
        XCTAssertTrue(store.canRun, "a new store with a daemon that offers, switch on")

        store.connectionChanged(false)
        XCTAssertFalse(store.canRun)

        store.connectionChanged(true)
        XCTAssertTrue(store.canRun)
    }

    // MARK: A daemon that does not know offers

    func testWithoutTheAdvertisedFeatureNoOfferIsFoundAndNothingCanRun() {
        ingest("focus-1", offer("a"))
        XCTAssertNotNil(store.offer(forTag: "focus-1", toolUseId: "toolu-a"))
        XCTAssertTrue(store.canRun)

        daemonAdvertisesOffers = false

        XCTAssertNil(store.offer(forTag: "focus-1", toolUseId: "toolu-a"),
                     "an older daemon would run a start's script as typed text: show no offer at all")
        XCTAssertFalse(store.canRun)
    }

    // MARK: The switch

    func testTheSwitchIsOnByDefault() {
        XCTAssertTrue(store.isEnabled)
        XCTAssertTrue(store.canRun)
    }

    func testTurningTheSwitchOffIsSavedSentOnceAndAnnounced() {
        store.setEnabled(false)

        XCTAssertFalse(store.isEnabled)
        XCTAssertFalse(store.canRun)
        XCTAssertEqual(sent.frames, [.setEnabled(false)])
        XCTAssertEqual(changes, [.availability], "every card redraws")
    }

    func testTheSwitchSurvivesRelaunch() {
        store.setEnabled(false)
        XCTAssertFalse(makeStore().isEnabled, "a new store on the same defaults reads the saved switch")

        store.setEnabled(true)
        XCTAssertTrue(makeStore().isEnabled)
    }

    func testSettingTheSwitchToItsCurrentValueSendsItAgainButAnnouncesNoChange() {
        store.setEnabled(true)

        XCTAssertTrue(store.isEnabled)
        XCTAssertEqual(sent.frames, [.setEnabled(true)])
        XCTAssertTrue(changes.isEmpty, "nothing changed, so no card needs to redraw: \(changes)")

        store.setEnabled(false)
        changes.removeAll()
        store.setEnabled(false)
        XCTAssertEqual(sent.frames, [.setEnabled(true), .setEnabled(false), .setEnabled(false)])
        XCTAssertTrue(changes.isEmpty, "\(changes)")
    }

    func testTheSwitchIsSentAgainAfterEachSubscribeWithItsCurrentValue() {
        store.resendEnabled()
        XCTAssertEqual(sent.frames, [.setEnabled(true)])

        store.setEnabled(false)
        sent.frames.removeAll()
        changes.removeAll()
        store.resendEnabled()
        XCTAssertEqual(sent.frames, [.setEnabled(false)], "the daemon forgot it: tell it what the operator chose")
        XCTAssertTrue(changes.isEmpty, "a resend changes nothing on screen")
        XCTAssertFalse(store.isEnabled)
    }

    func testTheSwitchIsSentAgainEveryTimeItIsAskedFor() {
        store.resendEnabled()
        store.resendEnabled()

        XCTAssertEqual(sent.frames, [.setEnabled(true), .setEnabled(true)])
    }

    func testWithTheSwitchOffALiveOfferReadsAsDisabledAndAnyOtherStateIsKept() {
        let live = offer("a", state: .live)
        let expired = offer("b", state: .expired)
        let notHere = offer("c", state: .notRunnableHere)

        XCTAssertEqual(store.effectiveState(of: live), .live)
        XCTAssertEqual(store.effectiveState(of: expired), .expired)
        XCTAssertEqual(store.effectiveState(of: notHere), .notRunnableHere)

        store.setEnabled(false)
        XCTAssertEqual(store.effectiveState(of: live), .disabled, "whatever the daemon last said")
        XCTAssertFalse(store.effectiveState(of: live).isLive)

        store.setEnabled(true)
        XCTAssertEqual(store.effectiveState(of: live), .live)
    }

    func testSwitchingOffKeepsTheOffersSoTheyReturnWhenSwitchedOn() {
        ingest("focus-1", offer("a"))

        store.setEnabled(false)
        XCTAssertNotNil(store.offer(forTag: "focus-1", toolUseId: "toolu-a"), "the card still shows the command, disabled")

        store.setEnabled(true)
        XCTAssertEqual(store.offer(forTag: "focus-1", toolUseId: "toolu-a")?.state, .live)
    }

    // MARK: The one-second render guard

    func testACardCannotBeRunInTheFirstSecondItIsOnScreen() {
        XCTAssertFalse(store.renderGuardPassed(appearedAt: nil), "a card that has not appeared has no clock")

        let appeared = clock.at(0)
        clock.date = clock.at(0)
        XCTAssertFalse(store.renderGuardPassed(appearedAt: appeared), "the instant it appears")
        clock.date = clock.at(0.99)
        XCTAssertFalse(store.renderGuardPassed(appearedAt: appeared), "0.99 s")
        clock.date = clock.at(1)
        XCTAssertTrue(store.renderGuardPassed(appearedAt: appeared), "1 s")
        clock.date = clock.at(60)
        XCTAssertTrue(store.renderGuardPassed(appearedAt: appeared), "and it stays passed")
    }

    func testSwitchingOffersBackOnRestartsTheGuardOfACardThatAppearedEarlier() {
        let appearedEarlier = clock.at(-10)
        XCTAssertTrue(store.renderGuardPassed(appearedAt: appearedEarlier), "harness: 10 s on screen is past the guard")

        store.setEnabled(false)
        store.setEnabled(true)

        XCTAssertFalse(store.renderGuardPassed(appearedAt: appearedEarlier), "just switched back on")
        clock.date = clock.at(0.99)
        XCTAssertFalse(store.renderGuardPassed(appearedAt: appearedEarlier))
        clock.date = clock.at(1)
        XCTAssertTrue(store.renderGuardPassed(appearedAt: appearedEarlier), "1 s after the switch came back on")
    }

    func testReconnectingRestartsTheGuardOfACardThatAppearedEarlier() {
        let appearedEarlier = clock.at(-10)
        store.connectionChanged(false)
        clock.date = clock.at(5)

        store.connectionChanged(true)

        XCTAssertFalse(store.renderGuardPassed(appearedAt: appearedEarlier), "just reconnected")
        clock.date = clock.at(5.99)
        XCTAssertFalse(store.renderGuardPassed(appearedAt: appearedEarlier))
        clock.date = clock.at(6)
        XCTAssertTrue(store.renderGuardPassed(appearedAt: appearedEarlier), "1 s after reconnecting")
    }

    func testACardThatAppearsAfterARestartWaitsItsOwnSecond() {
        store.setEnabled(false)
        store.setEnabled(true)                 // restart at 0
        let appearedLater = clock.at(5)

        clock.date = clock.at(5.5)
        XCTAssertFalse(store.renderGuardPassed(appearedAt: appearedLater))
        clock.date = clock.at(6)
        XCTAssertTrue(store.renderGuardPassed(appearedAt: appearedLater))
    }

    // MARK: The menu item: only a person flips the switch

    private func makeControl() -> (window: NSWindow, control: NSView) {
        let window = GestureFixtures.offscreenWindow()
        addTeardownBlock { window.close() }
        return (window, GestureFixtures.control(in: window))
    }

    func testAPersonsMenuChoiceChangesTheSwitchAndSendsItOnce() {
        let rig = RunStoreRig()
        let (window, control) = makeControl()
        // A choice from the menu bar carries the click that tracked the menu, which belongs to the menu's window.
        let menuWindow = GestureFixtures.offscreenWindow()
        addTeardownBlock { menuWindow.close() }

        let changed = CommandOfferMenu.setEnabled(false, event: RunEvents.human(in: menuWindow), control: control,
                                                  store: store, gate: rig.gate())

        XCTAssertTrue(changed)
        XCTAssertFalse(store.isEnabled)
        XCTAssertEqual(sent.frames, [.setEnabled(false)])
        XCTAssertTrue(rig.sent.frames.isEmpty, "a person's choice is not reported")

        let back = CommandOfferMenu.setEnabled(true, event: RunEvents.humanKey(in: window), control: control,
                                               store: store, gate: rig.gate())
        XCTAssertTrue(back)
        XCTAssertTrue(store.isEnabled)
        XCTAssertEqual(sent.frames, [.setEnabled(false), .setEnabled(true)])
    }

    /// Asserts the switch did not move, nothing went to the daemon about offers, and exactly one menu refusal
    /// was reported through `rig`.
    private func assertRefused(_ changed: Bool, _ rig: RunStoreRig, startedOn: Bool, _ why: String,
                               file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertFalse(changed, why, file: file, line: line)
        XCTAssertEqual(store.isEnabled, startedOn, "\(why): the switch must not move", file: file, line: line)
        XCTAssertTrue(sent.frames.isEmpty, "\(why): no command_offers_set_enabled may be sent: \(sent.frames)",
                      file: file, line: line)
        XCTAssertEqual(rig.sent.refusalReports, [.menu], "\(why): reported once as a menu refusal", file: file, line: line)
        XCTAssertEqual(rig.sent.frames.count, 1, why, file: file, line: line)
    }

    func testAnAppControlEventCannotFlipTheSwitchAndIsReported() throws {
        let rig = RunStoreRig()
        let (window, control) = makeControl()

        let changed = CommandOfferMenu.setEnabled(false, event: try RunEvents.appControl(in: window), control: control,
                                                  store: store, gate: rig.gate())

        assertRefused(changed, rig, startedOn: true, "a synthetic click")
    }

    func testAnAppControlEventCannotTurnOffersBackOnForTheOperator() throws {
        let rig = RunStoreRig()
        let (window, control) = makeControl()
        store.setEnabled(false)
        sent.frames.removeAll()

        let changed = CommandOfferMenu.setEnabled(true, event: try RunEvents.appControl(in: window), control: control,
                                                  store: store, gate: rig.gate())

        assertRefused(changed, rig, startedOn: false, "a synthetic click turning offers on")
    }

    func testAStaleEventCannotFlipTheSwitchAndIsReported() {
        let rig = RunStoreRig()
        let (window, control) = makeControl()

        let changed = CommandOfferMenu.setEnabled(false, event: RunEvents.stale(in: window), control: control,
                                                  store: store, gate: rig.gate())

        assertRefused(changed, rig, startedOn: true, "a stale event")
    }

    func testAnAccessibilityPressWithVoiceOverOffCannotFlipTheSwitchAndIsReported() {
        let rig = RunStoreRig()
        let (_, control) = makeControl()

        let changed = CommandOfferMenu.setEnabled(false, event: nil, control: control, store: store,
                                                  gate: rig.gate(voiceOver: false))

        assertRefused(changed, rig, startedOn: true, "an accessibility press with VoiceOver off")
    }

    func testAnAccessibilityPressWithVoiceOverOnFlipsTheSwitch() {
        let rig = RunStoreRig()
        let (_, control) = makeControl()

        let changed = CommandOfferMenu.setEnabled(false, event: nil, control: control, store: store,
                                                  gate: rig.gate(voiceOver: true))

        XCTAssertTrue(changed)
        XCTAssertFalse(store.isEnabled)
        XCTAssertEqual(sent.frames, [.setEnabled(false)])
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    func testTheQAInstanceLetsSyntheticInputFlipTheSwitch() throws {
        let rig = RunStoreRig()
        let (window, control) = makeControl()

        let changed = CommandOfferMenu.setEnabled(false, event: try RunEvents.appControl(in: window), control: control,
                                                  store: store, gate: rig.gate(allowsSynthetic: true))

        XCTAssertTrue(changed)
        XCTAssertFalse(store.isEnabled)
        XCTAssertEqual(sent.frames, [.setEnabled(false)])
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    func testARefusedAttemptDoesNotStopAPersonsNextOne() throws {
        let rig = RunStoreRig()
        let (window, control) = makeControl()
        _ = CommandOfferMenu.setEnabled(false, event: try RunEvents.appControl(in: window), control: control,
                                        store: store, gate: rig.gate())

        let changed = CommandOfferMenu.setEnabled(false, event: RunEvents.humanKey(in: window), control: control,
                                                  store: store, gate: rig.gate())

        XCTAssertTrue(changed)
        XCTAssertFalse(store.isEnabled)
    }
}

// MARK: - Running an offer: `RunCommandStore`

final class CommandOfferRunStoreTests: XCTestCase {

    private let sha = "4f8b42c22dd3729b519ba6f68d2da7cc5b2d606d05daed5ad5128cc03e6c6358"
    private let turn = UUID()
    private var rig: RunStoreRig!
    private var changes: [RunChange] = []
    private var cancellables: [AnyCancellable] = []

    override func setUp() {
        super.setUp()
        rig = RunStoreRig()
        let turn = self.turn
        rig.store.anchorProvider = { _ in turn }
        changes = []
        cancellables = [rig.store.changes.sink { [weak self] in self?.changes.append($0) }]
    }

    override func tearDown() {
        cancellables = []
        rig = nil
        super.tearDown()
    }

    private var store: RunCommandStore { rig.store }

    // MARK: Builders

    private struct OfferStart: Equatable {
        let clientRequestId: String
        let tag: String
        let offerId: String
        let sha256: String
        let gesture: RunGesture
    }

    private struct EditedStart: Equatable {
        let clientRequestId: String
        let tag: String
        let script: String
        let cwd: String?
        let gesture: RunGesture
        let editedFromOffer: String
    }

    private var offerStarts: [OfferStart] {
        rig.sent.frames.compactMap {
            if case .startOffer(let id, let tag, let offerId, let sha256, let gesture) = $0 {
                return OfferStart(clientRequestId: id, tag: tag, offerId: offerId, sha256: sha256, gesture: gesture)
            }
            return nil
        }
    }

    private var editedStarts: [EditedStart] {
        rig.sent.frames.compactMap {
            if case .startEdited(let id, let tag, let script, let cwd, let gesture, let offerId) = $0 {
                return EditedStart(clientRequestId: id, tag: tag, script: script, cwd: cwd, gesture: gesture,
                                   editedFromOffer: offerId)
            }
            return nil
        }
    }

    @discardableResult
    private func runOffer(tag: String = "focus-1", offerId: String = "offer-1", toolUseId: String = "toolu-1",
                          agent: String = "cody", gesture: RunGesture = .cmdRun) -> String {
        store.startOffer(tag: tag, offerId: offerId, sha256: sha, toolUseId: toolUseId, agent: agent, gesture: gesture)
    }

    @discardableResult
    private func runEdited(tag: String = "focus-1", script: String = "git status --short", cwd: String? = "/tmp/proj",
                           offerId: String = "offer-1", toolUseId: String = "toolu-1", agent: String = "cody") -> String {
        store.startEdited(tag: tag, script: script, cwd: cwd, editedFromOffer: offerId, toolUseId: toolUseId, agent: agent)
    }

    private func runWire(_ runId: String, requestId: String?, tag: String = "focus-1", script: String = "git status",
                         source: String, outcome: RunOutcome? = nil) -> RunCommandRunWire {
        RunCommandRunWire(runId: runId, clientRequestId: requestId, tag: tag, script: script, cwd: "/tmp/proj",
                          startedAt: Date(timeIntervalSince1970: 1_796_223_845), source: source, gesture: "cmd_run",
                          outcome: outcome, durationMs: outcome == nil ? nil : 5, output: .empty)
    }

    /// The daemon accepts the start named `requestId`.
    private func daemonStarts(_ runId: String = "run-1", requestId: String?, tag: String = "focus-1",
                              script: String = "git status", source: String = "offer") {
        store.ingest(.started(runWire(runId, requestId: requestId, tag: tag, script: script, source: source)))
    }

    private func snapshot(_ runs: [RunCommandRunWire]) {
        store.ingest(.snapshotBegin(runs: runs.count))
        for run in runs { store.ingest(.snapshotRun(run)) }
        store.ingest(.snapshotEnd(delivered: runs.count, failed: 0))
    }

    private func record(_ runId: String = "run-1", file: StaticString = #filePath, line: UInt = #line) throws -> RunRecord {
        try XCTUnwrap(store.record(runId), "no record for \(runId)", file: file, line: line)
    }

    // MARK: Sending

    func testRunningAnOfferSendsExactlyOneOfferStartAndReturnsItsRequestId() {
        let requestId = runOffer(tag: "focus-1", offerId: "offer-1", gesture: .cmdRun)

        XCTAssertEqual(rig.sent.frames.count, 1, "\(rig.sent.frames)")
        XCTAssertEqual(offerStarts, [OfferStart(clientRequestId: requestId, tag: "focus-1", offerId: "offer-1",
                                                sha256: sha, gesture: .cmdRun)])
        XCTAssertFalse(requestId.isEmpty)
    }

    func testTheGestureThatStartedTheRunGoesWithIt() {
        runOffer(gesture: .shiftReview)

        XCTAssertEqual(offerStarts.map(\.gesture), [.shiftReview])
    }

    func testEachStartIsItsOwnRequest() {
        let first = runOffer(offerId: "offer-1", toolUseId: "toolu-1")
        let second = runOffer(offerId: "offer-2", toolUseId: "toolu-2")

        XCTAssertNotEqual(first, second)
        XCTAssertEqual(offerStarts.map(\.clientRequestId), [first, second])
        XCTAssertEqual(offerStarts.map(\.offerId), ["offer-1", "offer-2"])
    }

    func testRunningAnEditedOfferSendsExactlyOneEditedStartThatNamesTheOffer() {
        let requestId = runEdited(tag: "focus-1", script: "git status --short\n  echo done", cwd: "/tmp/proj",
                                  offerId: "offer-1")

        XCTAssertEqual(rig.sent.frames.count, 1, "\(rig.sent.frames)")
        XCTAssertEqual(editedStarts, [EditedStart(clientRequestId: requestId, tag: "focus-1",
                                                  script: "git status --short\n  echo done", cwd: "/tmp/proj",
                                                  gesture: .shiftReview, editedFromOffer: "offer-1")])
    }

    // MARK: The result card of a run started from an offer

    func testARunStartedFromAnOfferRemembersItsCommandCardAndItsAgent() throws {
        let requestId = runOffer(toolUseId: "toolu-1", agent: "cody")

        daemonStarts("run-1", requestId: requestId)

        let run = try record()
        XCTAssertEqual(run.offerToolUseId, "toolu-1")
        XCTAssertEqual(run.source, .offered(agent: "cody", focus: ""))
        XCTAssertEqual(run.source.label, "Offered by cody")
        XCTAssertFalse(run.offerEdited)
        XCTAssertEqual(run.anchorTurnId, turn, "anchored to the newest turn of the focus")
        XCTAssertEqual(run.script, "git status", "what the daemon ran")
        XCTAssertTrue(run.isRunning)
        XCTAssertTrue(changes.contains(.started(clientRequestId: requestId, runId: "run-1")),
                      "the card that asked finds out its run started: \(changes)")
    }

    func testTheResultCardIsFoundUnderItsCommandCardInItsOwnFocusOnly() throws {
        let requestId = runOffer(tag: "focus-1", toolUseId: "toolu-1")
        daemonStarts("run-1", requestId: requestId, tag: "focus-1")

        XCTAssertEqual(store.entries(forOfferToolUseId: "toolu-1", tag: "focus-1").count, 1)
        guard case .run(let run) = try XCTUnwrap(store.entries(forOfferToolUseId: "toolu-1", tag: "focus-1").first) else {
            return XCTFail("not a run card")
        }
        XCTAssertEqual(run.runId, "run-1")
        XCTAssertTrue(store.entries(forOfferToolUseId: "toolu-1", tag: "focus-2").isEmpty)
        XCTAssertTrue(store.entries(forOfferToolUseId: "toolu-other", tag: "focus-1").isEmpty)
        XCTAssertEqual(store.offerToolUseIds(forTag: "focus-1"), ["toolu-1"])
        XCTAssertTrue(store.offerToolUseIds(forTag: "focus-2").isEmpty)
    }

    func testTwoRunsOfOneOfferAreBothUnderItsCardOldestFirst() {
        let first = runOffer(toolUseId: "toolu-1")
        daemonStarts("run-1", requestId: first)
        let second = runOffer(toolUseId: "toolu-1")
        daemonStarts("run-2", requestId: second)

        let ids = store.entries(forOfferToolUseId: "toolu-1", tag: "focus-1").compactMap { entry -> String? in
            if case .run(let run) = entry { return run.runId }
            return nil
        }
        XCTAssertEqual(ids, ["run-1", "run-2"])
    }

    func testARunShownUnderItsCommandCardIsLeftOutOfTheCardsAtTheEndOfTheTurn() {
        let requestId = runOffer(toolUseId: "toolu-1")
        daemonStarts("run-1", requestId: requestId)
        daemonStarts("run-plain", requestId: nil, source: "typed")

        XCTAssertEqual(store.records(anchoredTo: turn, tag: "focus-1").map(\.runId), ["run-1", "run-plain"],
                       "without a command card to sit under, it sits at the end of its turn")
        XCTAssertEqual(store.records(anchoredTo: turn, tag: "focus-1", excludingOfferToolUseIds: ["toolu-1"]).map(\.runId),
                       ["run-plain"], "the transcript shows it under toolu-1")
        XCTAssertEqual(store.records(anchoredTo: turn, tag: "focus-1", excludingOfferToolUseIds: ["toolu-other"]).map(\.runId),
                       ["run-1", "run-plain"], "another card's id hides nothing")
    }

    func testARunShownUnderItsCommandCardIsNotListedAmongTheCardsWithNoTurn() {
        let requestId = runOffer(toolUseId: "toolu-1")
        daemonStarts("run-1", requestId: requestId)
        daemonStarts("run-plain", requestId: nil, source: "typed")
        func ids(shownUnder: Set<String>) -> [String] {
            store.entriesWithoutAnchor(forTag: "focus-1", loadedTurns: [], shownUnderOfferToolUseIds: shownUnder)
                .compactMap { entry -> String? in
                    if case .run(let run) = entry { return run.runId }
                    return nil
                }
        }

        XCTAssertEqual(ids(shownUnder: []), ["run-1", "run-plain"], "its turn is not loaded and no card shows it")
        XCTAssertEqual(ids(shownUnder: ["toolu-1"]), ["run-plain"], "a card shows it: not twice")
    }

    func testAnEditedOfferIsTheOperatorsOwnRunThatStillSitsUnderItsCommandCard() throws {
        let requestId = runEdited(toolUseId: "toolu-1", agent: "cody")

        daemonStarts("run-1", requestId: requestId, script: "git status --short", source: "typed")

        let run = try record()
        XCTAssertTrue(run.offerEdited)
        XCTAssertEqual(run.source, .you, "the operator wrote what ran")
        XCTAssertEqual(run.source.label, "You")
        XCTAssertEqual(run.offerToolUseId, "toolu-1")
        XCTAssertEqual(run.script, "git status --short")
        XCTAssertEqual(store.entries(forOfferToolUseId: "toolu-1", tag: "focus-1").count, 1)
        XCTAssertEqual(store.offerToolUseIds(forTag: "focus-1"), ["toolu-1"])
        XCTAssertEqual(run.anchorTurnId, turn)
    }

    func testARunTheOperatorTypedHasNoCommandCard() throws {
        store.start(tag: "focus-1", script: "echo hi", cwd: nil)
        rig.daemonStartsLastRequest(runId: "run-1")

        let run = try record()
        XCTAssertNil(run.offerToolUseId)
        XCTAssertFalse(run.offerEdited)
        XCTAssertEqual(run.source, .you)
        XCTAssertTrue(store.offerToolUseIds(forTag: "focus-1").isEmpty)
        XCTAssertTrue(store.entries(forOfferToolUseId: "toolu-1", tag: "focus-1").isEmpty)
    }

    func testARunTheOperatorTypedAfterAnOfferStaysTheOperatorsOwn() throws {
        runOffer(toolUseId: "toolu-1")          // asked for, never answered
        store.start(tag: "focus-1", script: "echo hi", cwd: nil)
        rig.daemonStartsLastRequest(runId: "run-typed")

        let run = try record("run-typed")
        XCTAssertNil(run.offerToolUseId, "a pending offer start must not attach to someone else's run")
        XCTAssertEqual(run.source, .you)
    }

    // MARK: A run from an offer this app never saw

    func testAnOfferRunKnownOnlyFromASnapshotIsAnAgentsRunWithoutAName() throws {
        snapshot([runWire("run-1", requestId: nil, source: "offer", outcome: .exit(code: 0))])

        let run = try record()
        XCTAssertEqual(run.source, .offered(agent: "", focus: ""))
        XCTAssertEqual(run.source.label, "Offered by an agent")
        XCTAssertNil(run.offerToolUseId, "no command card to sit under")
        XCTAssertFalse(run.offerEdited)
    }

    func testAnOfferRunStartedWithoutAnyRequestThisAppMadeIsAnAgentsRunWithoutAName() throws {
        daemonStarts("run-1", requestId: "some-other-windows-request", source: "offer")

        let run = try record()
        XCTAssertEqual(run.source.label, "Offered by an agent")
        XCTAssertNil(run.offerToolUseId)
    }

    // MARK: The binding across a snapshot and a lost connection

    func testTheCommandCardOfARunSurvivesASnapshotBegin() throws {
        let requestId = runOffer(toolUseId: "toolu-1", agent: "cody")
        daemonStarts("run-1", requestId: requestId)

        // A window's second connection: the daemon sends every run again, naming no request.
        snapshot([runWire("run-1", requestId: nil, source: "offer")])

        let run = try record()
        XCTAssertEqual(run.offerToolUseId, "toolu-1")
        XCTAssertEqual(run.source, .offered(agent: "cody", focus: ""))
        XCTAssertEqual(store.entries(forOfferToolUseId: "toolu-1", tag: "focus-1").count, 1)
    }

    func testAnEditedRunKeepsItsCommandCardAndItsOwnerThroughASnapshotBegin() throws {
        let requestId = runEdited(toolUseId: "toolu-1")
        daemonStarts("run-1", requestId: requestId, source: "typed")

        snapshot([runWire("run-1", requestId: nil, source: "typed", outcome: .exit(code: 0))])

        let run = try record()
        XCTAssertEqual(run.offerToolUseId, "toolu-1")
        XCTAssertTrue(run.offerEdited)
        XCTAssertEqual(run.source, .you)
    }

    func testTheCommandCardOfARunDoesNotSurviveALostConnection() throws {
        let requestId = runOffer(toolUseId: "toolu-1", agent: "cody")
        daemonStarts("run-1", requestId: requestId)

        store.connectionChanged(false)
        store.connectionChanged(true)
        snapshot([runWire("run-1", requestId: nil, source: "offer")])

        let run = try record()
        XCTAssertNil(run.offerToolUseId, "the daemon's snapshot cannot say which card it came from")
        XCTAssertEqual(run.source, .offered(agent: "", focus: ""))
        XCTAssertEqual(run.source.label, "Offered by an agent")
        XCTAssertTrue(store.entries(forOfferToolUseId: "toolu-1", tag: "focus-1").isEmpty)
    }

    func testAnOfferStartWhoseAnswerNeverCameIsForgottenWithTheConnection() throws {
        let requestId = runOffer(toolUseId: "toolu-1", agent: "cody")

        store.connectionChanged(false)
        store.connectionChanged(true)
        daemonStarts("run-1", requestId: requestId)    // a late answer to a request from the dead connection

        let run = try record()
        XCTAssertNil(run.offerToolUseId)
    }

    // MARK: Refusals

    func testARefusedStartIsAnnouncedWithTheRequestItAnswersAndCreatesNoRun() {
        let requestId = runOffer(toolUseId: "toolu-1")

        rig.daemonRefuses(requestId: requestId, code: "offer_changed", detail: "not the one that was shown")

        XCTAssertTrue(changes.contains(.refused(RunCommandRefusedWire(clientRequestId: requestId, code: "offer_changed",
                                                                      detail: "not the one that was shown"))),
                      "the card matches the refusal to itself by the request id: \(changes)")
        XCTAssertFalse(store.hasRuns)
        XCTAssertTrue(store.entries(forOfferToolUseId: "toolu-1", tag: "focus-1").isEmpty)
    }

    func testARefusalForOneRequestNamesOnlyThatRequest() {
        let first = runOffer(offerId: "offer-1", toolUseId: "toolu-1")
        let second = runOffer(offerId: "offer-2", toolUseId: "toolu-2")

        rig.daemonRefuses(requestId: second, code: "offer_not_live")

        let refusals = changes.compactMap { change -> RunCommandRefusedWire? in
            if case .refused(let wire) = change { return wire }
            return nil
        }
        XCTAssertEqual(refusals.map(\.clientRequestId), [second])
        XCTAssertNotEqual(first, second)
    }

    // MARK: Never sent again

    func testNothingSendsAnOfferStartAgainAfterARefusalOrALostConnection() {
        let requestId = runOffer(toolUseId: "toolu-1")
        XCTAssertEqual(rig.sent.frames.count, 1)

        rig.daemonRefuses(requestId: requestId, code: "offer_too_new")
        XCTAssertEqual(rig.sent.frames.count, 1, "a refusal is shown, never retried")

        store.connectionChanged(false)
        store.connectionChanged(true)
        XCTAssertEqual(rig.sent.frames.count, 1, "a lost connection is never retried")
        XCTAssertEqual(offerStarts.count, 1)
    }

    func testNothingSendsAnEditedStartAgainAfterARefusalOrALostConnection() {
        let requestId = runEdited(toolUseId: "toolu-1")

        rig.daemonRefuses(requestId: requestId, code: "offer_not_live")
        store.connectionChanged(false)
        store.connectionChanged(true)
        snapshot([])

        XCTAssertEqual(rig.sent.frames.count, 1)
        XCTAssertEqual(editedStarts.count, 1)
    }

    func testAStartedRunDoesNotSendAnythingMore() {
        let requestId = runOffer(toolUseId: "toolu-1")

        daemonStarts("run-1", requestId: requestId)
        rig.daemonPrints("run-1", "output\n")
        rig.daemonFinishes("run-1")
        snapshot([runWire("run-1", requestId: nil, source: "offer", outcome: .exit(code: 0))])

        XCTAssertEqual(rig.sent.frames.count, 1, "\(rig.sent.frames)")
    }
}
