import XCTest
import AppKit
import Combine
import NostromoKit

// The who-can-connect chip (`AccessChip`) in the composer's bar, its popover and the sidebar lock.
//
// Contract:
//   * the chip reads `Mac only` / `Devices: read` / `Devices: send` with the lock or the devices glyph; Mac only is
//     the neutral secondary colour, read the label colour, send the accent; each at least 4.5:1 on the chip's fill
//     over the bar; VoiceOver says "Device access", the state as its value and a hint that says whether it can be
//     changed;
//   * no entry (no feature, no connection, no session entry) means no chip and no width;
//   * the chip has its own slot, `AccessChip.fullWidth` for every state, between the mode chip and the model chip;
//     as the bar narrows the background slot gives way first, then the mode chip, then the access chip's text (the
//     glyph stays), then the access chip, then the model chip; the composer keeps its minimum while it can;
//   * pressing the chip opens the popover, which redraws from the store while open; its lines are accessibility
//     elements in order, buttons after them; the confirmation carries the production-shell sentence exactly when
//     the session touched a remote shell (in a blocker or a mark, including `from_remote_shell` alone);
//   * the confirmation's Share is a decision, not a reflex: it sends nothing for a press that is part of a
//     double-click, nor before the confirmation has been on screen for `SharingGate.armDelay`; after that one
//     deliberate single click, key press or VoiceOver press sends it once. It sits on the opposite side from the
//     button that opened the confirmation, inside the popover's width;
//   * Keep on This Mac (a tightening) is there and sends at once whatever the daemon's health or availability;
//     a `not_saved` health adds one line saying the last change was not saved, and no other health does;
//   * the chip answers Return and keypad Enter as well as Space;
//   * the popover's times follow the calendar it is given (tests pass a fixed one, never the Mac's zone);
//   * a sidebar row kept on this Mac shows a lock spoken as "Kept on this Mac".
//
// Mutations (to be run by hand), and the tests that fail for each:
//   K1 access text priority above the model chip (accessTextPriority > 700) -> testThePartsGiveWayInOrderBackgroundModeAccessTextAccessChipModel
//   K2 slot width follows the text (width = this state's text, not fullWidth) -> testTheSlotIsTheSameWidthForEveryState, testTheComposerDoesNotMoveWhenTheStateChanges
//   K3 remote-shell warning missing when only from_remote_shell             -> testTheConfirmationWarnsAboutAProductionShellExactlyWhenTheSessionTouchedOne
//   K4 lock glyph shown without the feature                                 -> testAKeptRowShowsTheLockOnlyWhenTheStoreSaysSo (and DeviceSharingStoreTests.testTheSidebarLockFollowsTheFeatureTheConnectionAndTheEntry)
//   K5 chip colour wrong for a state                                        -> testEachStateIsDrawnInItsOwnColour
//   K6 chip hidden state wrong / width reserved with no entry               -> testWithoutAnEntryTheChipIsHiddenAndTakesNoWidth
//   K7 popover lines not accessibility elements, or buttons before lines    -> testThePopoverLinesAreAccessibilityElementsInOrderWithTheButtonAfter
//   K8 popover not redrawn from the store                                   -> testTheOpenPopoverFollowsTheStoreWithoutReopening
//   K9 contrast below 4.5:1                                                 -> testEveryStatesColourIsLegibleOnTheChipFillOverTheBar
//   K10 VoiceOver label/value/hint wrong                                    -> testVoiceOverGetsTheLabelTheStateAndAHintPerAction
//   K11 the confirmation's Share is armed at once (no arm delay)            -> testAPressBeforeTheArmDelaySendsNothing, testADoubleClickOnTheConfirmationsShareSendsNothing
//   K12 a double-click confirms (clickCount not checked)                    -> testADoubleClickOnTheConfirmationsShareSendsNothing
//   K13 the confirmation's Share sits where the opening button was          -> testTheConfirmationsShareDoesNotSitWhereTheOpeningButtonWas
//   K14 not_saved health adds no line / every health adds it                -> testTheNotSavedLineShowsExactlyWhenTheDaemonSaysNotSaved
//   K15 Keep hidden or blocked by a health or availability                  -> testKeepIsThereAndWorksWhateverTheHealthAndAvailability
//   K16 Return (36) or keypad Enter (76) not handled by the chip            -> testTheChipPressesOnReturnAndKeypadEnter
//   K17 popover times read the Mac's zone (calendar ignored)                -> testThePopoverLinesAreAccessibilityElementsInOrderWithTheButtonAfter
final class AccessChipTests: XCTestCase {

    private var keepAlive: [AnyObject] = []
    private var bars: [ReplInputBar] = []
    private var windows: [NSWindow] = []

    override func setUp() {
        super.setUp()
        _ = NSApplication.shared
        AppAppearance.apply(to: NSApplication.shared)
        keepAlive = []
        bars = []
        windows = []
    }

    override func tearDown() {
        bars.forEach { $0.accessPopover?.close() }
        bars = []
        windows.forEach { $0.close() }
        windows = []
        keepAlive = []
        super.tearDown()
    }

    // MARK: Chip alone

    private func chip(_ access: SharingAccess, action: SharingOffer = .none) -> AccessChip {
        let chip = AccessChip()
        chip.apply(DSS.session("gate", access: access, action: action))
        return chip
    }

    func testEachStateReadsItsOwnTextAndGlyph() {
        XCTAssertEqual(chip(.macOnly).title, "Mac only")
        XCTAssertEqual(chip(.read).title, "Devices: read")
        XCTAssertEqual(chip(.send).title, "Devices: send")
        XCTAssertEqual(AccessCopy.glyph(.macOnly), "lock.laptopcomputer")
        XCTAssertEqual(AccessCopy.glyph(.read), "ipad.and.iphone")
        XCTAssertEqual(AccessCopy.glyph(.send), "ipad.and.iphone")
        for name in ["lock.laptopcomputer", "ipad.and.iphone"] {
            XCTAssertNotNil(NSImage(systemSymbolName: name, accessibilityDescription: nil),
                            "\(name) is a symbol this macOS has: a missing one would leave the chip with no glyph")
        }
    }

    func testEachStateIsDrawnInItsOwnColour() {
        XCTAssertEqual(chip(.macOnly).tint, AccessChip.secondaryColor, "Mac only is neutral, never red")
        XCTAssertEqual(chip(.read).tint, AccessChip.labelColor)
        XCTAssertEqual(chip(.send).tint, AccessChip.accentColor)
        XCTAssertNotEqual(AccessChip.secondaryColor, AccessChip.labelColor)
        XCTAssertNotEqual(AccessChip.labelColor, AccessChip.accentColor)
    }

    func testVoiceOverGetsTheLabelTheStateAndAHintPerAction() {
        let values: [(SharingAccess, String)] = [(.macOnly, "Kept on this Mac"), (.read, "Your devices can read"),
                                                 (.send, "Your devices can read and send")]
        let hints: [(SharingOffer, String)] = [(.share, "Shows why and lets you change it"),
                                               (.keep, "Shows why and lets you change it"),
                                               (.none, "Shows why")]
        for (access, value) in values {
            for (action, hint) in hints {
                let c = chip(access, action: action)
                XCTAssertEqual(c.accessibilityLabel(), "Device access", "\(access)/\(action)")
                XCTAssertEqual(c.accessibilityValue() as? String, value, "\(access)/\(action)")
                XCTAssertEqual(c.accessibilityHelp(), hint, "\(access)/\(action)")
                XCTAssertEqual(c.accessibilityRole(), .button)
            }
        }
    }

    func testTheHintAndValueFollowTheChipWhenItsStateChanges() {
        let c = chip(.macOnly, action: .share)
        c.apply(DSS.session("gate", access: .send, action: .none))
        XCTAssertEqual(c.accessibilityValue() as? String, "Your devices can read and send")
        XCTAssertEqual(c.accessibilityHelp(), "Shows why")
        XCTAssertEqual(c.accessibilityLabel(), "Device access", "the label does not change with the state")
    }

    func testWithoutAnEntryTheChipIsHiddenAndTakesNoWidth() {
        let c = AccessChip()
        XCTAssertTrue(c.isHidden, "a new chip says nothing")
        c.apply(DSS.session("gate", access: .read))
        XCTAssertFalse(c.isHidden)
        c.apply(nil)
        XCTAssertTrue(c.isHidden)
    }

    // MARK: Contrast (by arithmetic)

    private func channel(_ v: CGFloat) -> Double {
        let c = Double(v)
        return c <= 0.03928 ? c / 12.92 : pow((c + 0.055) / 1.055, 2.4)
    }

    private func luminance(_ color: NSColor) -> Double {
        guard let c = color.usingColorSpace(.sRGB) else { return 0 }
        return 0.2126 * channel(c.redComponent) + 0.7152 * channel(c.greenComponent) + 0.0722 * channel(c.blueComponent)
    }

    private func over(_ color: NSColor, _ background: NSColor) -> NSColor {
        let top = color.usingColorSpace(.sRGB) ?? color
        let bottom = background.usingColorSpace(.sRGB) ?? background
        let a = top.alphaComponent
        return NSColor(srgbRed: top.redComponent * a + bottom.redComponent * (1 - a),
                       green: top.greenComponent * a + bottom.greenComponent * (1 - a),
                       blue: top.blueComponent * a + bottom.blueComponent * (1 - a), alpha: 1)
    }

    private func ratio(_ a: NSColor, _ b: NSColor) -> Double {
        let (x, y) = (luminance(a), luminance(b))
        return (max(x, y) + 0.05) / (min(x, y) + 0.05)
    }

    func testEveryStatesColourIsLegibleOnTheChipFillOverTheBar() {
        let fill = over(AccessChip.fillColor, Theme.bgBar)
        for access in [SharingAccess.macOnly, .read, .send] {
            let text = over(AccessChip.color(for: access), fill)
            let r = ratio(text, fill)
            XCTContext.runActivity(named: "access chip contrast \(access): \(String(format: "%.2f", r)):1") { _ in }
            XCTAssertGreaterThanOrEqual(r, 4.5, "\(access): \(r):1 on the chip fill over the bar")
        }
    }

    func testTheChipColoursAreExplicitValuesNotDynamicSystemColours() {
        // A system colour resolves per appearance and goes dark-on-dark on this always-dark UI (#234).
        for color in [AccessChip.secondaryColor, AccessChip.labelColor, AccessChip.accentColor, AccessChip.fillColor] {
            XCTAssertNotNil(color.usingColorSpace(.sRGB))
            XCTAssertNotEqual(color.type, .catalog, "\(color) must not be a catalog (dynamic) colour")
        }
    }

    // MARK: In the bar

    private typealias Rig = (bar: ReplInputBar, window: RigWindow, store: DeviceSharingStore, transport: DSSTransport, fold: TranscriptFoldStore)

    private func makeRig(width: CGFloat = 600, store: DeviceSharingStore? = nil, session: SessionSharingWire? = nil,
                         model: Bool = false, visible: Bool = false) -> Rig {
        let size = NSSize(width: width, height: 60)
        let window = visible ? ba3uiVisibleWindow(self, size: size) : makeRigWindow(self, size: size)
        let world = BA3UIWorld(self)
        let transport = DSSTransport()
        let sharing = store ?? DSS.connectedStore(transport, state: session.map { DSS.state([$0]) })
        let bar = ba3uiMakeBar(in: window, frame: NSRect(x: 0, y: 0, width: width, height: 60), tag: "gate", store: world.store)
        bars.append(bar)
        let fold = scrollRigFoldStore()
        bar.bindMode(tag: "gate", store: fold)
        if model {
            let sender = ModelRequestRecorder()
            let modelStore = ModelStore(sender: sender)
            modelStore.connectionChanged(true)
            keepAlive += [sender, modelStore]
            bar.bindModel(tag: "gate", agentName: "claudia", store: modelStore)
            modelStore.ingest(.sessionModelState(SessionModelStateWire(
                tag: "gate", recorded: RecordedModelWire(model: "sonnet", effort: nil, source: .focus),
                reported: ReportedModelWire(model: "claude-sonnet-5-5", family: "sonnet"), running: true)))
            modelWaitUntil { !bar.modelChip.isHidden }
        }
        bar.bindAccess(tag: "gate", store: sharing)
        world.ingest(world.running(100))
        keepAlive += [world, transport, sharing, fold]
        settle(bar, in: window)
        return (bar, window, sharing, transport, fold)
    }

    private func settle(_ bar: ReplInputBar, in window: NSWindow) {
        for _ in 0 ..< 3 {
            window.contentView?.layoutSubtreeIfNeeded()
            bar.layoutSubtreeIfNeeded()
        }
    }

    private func resize(_ rig: Rig, to width: CGFloat) {
        rig.window.setContentSize(NSSize(width: width, height: 60))
        rig.bar.setFrameSize(NSSize(width: width, height: 60))
        settle(rig.bar, in: rig.window)
    }

    private func composerFrame(_ bar: ReplInputBar) throws -> NSRect {
        try XCTUnwrap(bar.textView.enclosingScrollView?.frame, "the composer has a scroll view")
    }

    func testABarBoundToAStoreHoldingAnEntryShowsTheChip() {
        let rig = makeRig(session: DSS.session("gate", access: .read, action: .keep))
        XCTAssertFalse(rig.bar.accessChip.isHidden)
        XCTAssertEqual(rig.bar.accessChip.title, "Devices: read")
        XCTAssertEqual(rig.bar.accessChip.frame.width, AccessChip.fullWidth, accuracy: 0.5)
    }

    func testWithNoFeatureNoConnectionOrNoEntryTheChipTakesNoWidth() {
        func assertGone(_ rig: Rig, _ why: String, line: UInt = #line) {
            XCTAssertTrue(rig.bar.accessChip.isHidden, why, line: line)
            XCTAssertEqual(rig.bar.accessChip.frame.width, 0, accuracy: 0.5, why, line: line)
        }
        let state = DSS.state([DSS.session("gate", access: .read)])

        let transport = DSSTransport()
        let oldDaemon = DeviceSharingStore(transport: transport)
        oldDaemon.connectionChanged(connected: true, supported: false)
        oldDaemon.handle(.deviceSharingState(state))
        assertGone(makeRig(store: oldDaemon), "no feature")

        let offline = DeviceSharingStore(transport: transport)
        offline.handle(.deviceSharingState(state))
        assertGone(makeRig(store: offline), "no connection")

        assertGone(makeRig(session: DSS.session("somebody-else", access: .read)), "no entry for this session")
        assertGone(makeRig(), "no state yet")
        keepAlive.append(transport)
    }

    func testTheChipComesAndGoesWithTheStore() throws {
        let rig = makeRig(session: DSS.session("gate", access: .read))
        let composer = try composerFrame(rig.bar)
        XCTAssertFalse(rig.bar.accessChip.isHidden, "precondition")

        rig.store.connectionChanged(connected: false, supported: false)
        DSS.pump()
        settle(rig.bar, in: rig.window)
        XCTAssertTrue(rig.bar.accessChip.isHidden, "the connection dropped")
        XCTAssertEqual(rig.bar.accessChip.frame.width, 0, accuracy: 0.5)

        rig.store.connectionChanged(connected: true, supported: true)
        DSS.push(DSS.state([DSS.session("gate", access: .send)]), to: rig.store)
        DSS.pump()
        settle(rig.bar, in: rig.window)
        XCTAssertFalse(rig.bar.accessChip.isHidden)
        XCTAssertEqual(rig.bar.accessChip.title, "Devices: send")
        XCTAssertEqual(try composerFrame(rig.bar).width, composer.width, accuracy: 0.5, "the composer is where it was")
    }

    func testTheSlotIsTheSameWidthForEveryState() {
        let rig = makeRig(session: DSS.session("gate", access: .macOnly))
        var widths: [CGFloat] = []
        for access in [SharingAccess.macOnly, .read, .send, .macOnly] {
            DSS.push(DSS.state([DSS.session("gate", access: access)]), to: rig.store)
            DSS.pump()
            settle(rig.bar, in: rig.window)
            XCTAssertEqual(rig.bar.accessChip.title, AccessCopy.chipText(access), "precondition")
            widths.append(rig.bar.accessChip.frame.width)
        }
        for w in widths { XCTAssertEqual(w, AccessChip.fullWidth, accuracy: 0.5, "\(widths)") }
    }

    func testTheComposerDoesNotMoveWhenTheStateChanges() throws {
        for width in [CGFloat(600), 380] {
            let rig = makeRig(width: width, session: DSS.session("gate", access: .macOnly), model: true)
            let before = try composerFrame(rig.bar)
            for access in [SharingAccess.read, .send, .macOnly] {
                DSS.push(DSS.state([DSS.session("gate", access: access)]), to: rig.store)
                DSS.pump()
                settle(rig.bar, in: rig.window)
                XCTAssertEqual(try composerFrame(rig.bar), before, "\(Int(width)) pt, \(access): the composer did not move or resize")
            }
        }
    }

    func testTheChipSitsBetweenTheModeChipAndTheModelChip() throws {
        let rig = makeRig(width: 800, session: DSS.session("gate", access: .read), model: true)
        let mode = rig.bar.modeChip.frame, access = rig.bar.accessChip.frame, model = rig.bar.modelChip.frame
        XCTAssertGreaterThan(model.width, 0, "precondition: the model chip shows")
        XCTAssertLessThanOrEqual(mode.maxX, access.minX + 0.5, "the access chip is right of the mode chip")
        XCTAssertLessThanOrEqual(access.maxX, model.minX + 0.5, "and left of the model chip")
        XCTAssertGreaterThan(access.width, 0)
        XCTAssertLessThanOrEqual(try composerFrame(rig.bar).maxX, rig.bar.backgroundSlot.frame.minX + 0.5)
        XCTAssertEqual(access.height, AccessChip.height, accuracy: 0.5)
    }

    func testThePartsGiveWayInOrderBackgroundModeAccessTextAccessChipModel() throws {
        let rig = makeRig(width: 800, session: DSS.session("gate", access: .send), model: true)
        let fullSlot = BackgroundChip.slotWidth
        let fullMode = TranscriptModeChip.slotWidth
        let fullModel = rig.bar.modelChip.intrinsicContentSize.width
        struct Sample { var width: CGFloat; var slot: CGFloat; var mode: CGFloat; var fit: AccessChip.Fit; var model: CGFloat }
        var samples: [Sample] = []

        for width in stride(from: CGFloat(800), through: 180, by: -10) {
            resize(rig, to: width)
            let bar = rig.bar
            samples.append(Sample(width: width, slot: bar.backgroundSlot.frame.width, mode: bar.modeChip.frame.width,
                                  fit: bar.accessChip.fit, model: bar.modelChip.frame.width))
            if width >= 320 {
                let wanted = max(ReplInputBar.composerMinimumWidth, ReplInputBar.composerMinimumFraction * width)
                XCTAssertGreaterThanOrEqual(try composerFrame(bar).width, wanted - 0.5,
                                            "\(Int(width)) pt: the composer keeps at least \(wanted) pt")
            }
            XCTAssertEqual(rig.window.frame.width, width, accuracy: 0.5, "\(Int(width)) pt: the window must never widen to fit the bar")
        }

        let first = try XCTUnwrap(samples.first)
        XCTAssertEqual(first.slot, fullSlot, accuracy: 0.5, "precondition: at 800 pt nothing has given way")
        XCTAssertEqual(first.mode, fullMode, accuracy: 0.5)
        XCTAssertEqual(first.fit, .full)
        XCTAssertEqual(first.model, fullModel, accuracy: 0.5)

        let leastSlot = samples.map(\.slot).min() ?? 0
        let leastMode = samples.map(\.mode).min() ?? 0
        for s in samples {
            let w = "\(Int(s.width)) pt"
            if s.mode < fullMode - 0.5 {
                XCTAssertLessThanOrEqual(s.slot, leastSlot + 0.5, "\(w): the mode chip gives way only after the background slot has")
            }
            if s.fit != .full {
                XCTAssertLessThanOrEqual(s.mode, leastMode + 0.5, "\(w): the access chip's text goes only after the mode chip has given all it can")
                XCTAssertLessThanOrEqual(s.slot, leastSlot + 0.5, "\(w): and after the background slot")
            }
            if s.fit == .hidden {
                XCTAssertLessThanOrEqual(s.mode, leastMode + 0.5, "\(w): the chip itself goes after the mode chip")
            }
            if s.model < fullModel - 0.5 {
                XCTAssertEqual(s.fit, .hidden, "\(w): the model chip gives way only once the access chip is gone")
                XCTAssertLessThanOrEqual(s.mode, leastMode + 0.5, "\(w): and after the mode chip")
                XCTAssertLessThanOrEqual(s.slot, leastSlot + 0.5, "\(w): and after the background slot")
            }
        }
        XCTAssertTrue(samples.contains { $0.slot < fullSlot - 0.5 && $0.mode > fullMode - 0.5 },
                      "somewhere the background slot has given way while the mode chip is whole")
        XCTAssertTrue(samples.contains { $0.mode < fullMode - 0.5 && $0.fit == .full },
                      "somewhere the mode chip has given way while the access chip is whole")
        XCTAssertTrue(samples.contains { $0.fit == .glyphOnly && $0.model > fullModel - 0.5 },
                      "somewhere the access chip shows its glyph alone while the model chip is whole")
        XCTAssertTrue(samples.contains { $0.fit == .hidden && $0.model > fullModel - 0.5 },
                      "somewhere the access chip is gone while the model chip is whole")
        XCTAssertTrue(samples.contains { $0.model < fullModel - 0.5 }, "and in the narrowest panes the model chip gives way last")
    }

    func testTheChipReturnsWhenThePaneWidensAgain() {
        let rig = makeRig(width: 800, session: DSS.session("gate", access: .read), model: true)
        resize(rig, to: 300)
        XCTAssertNotEqual(rig.bar.accessChip.fit, .full, "precondition: it gave way at 300 pt")

        resize(rig, to: 800)

        XCTAssertEqual(rig.bar.accessChip.fit, .full)
        XCTAssertFalse(rig.bar.accessChip.isHidden)
        XCTAssertEqual(rig.bar.accessChip.frame.width, AccessChip.fullWidth, accuracy: 0.5)
    }

    func testAChipThatGaveWayStillSpeaksItsStateToVoiceOver() {
        let rig = makeRig(width: 800, session: DSS.session("gate", access: .macOnly, action: .share), model: true)
        resize(rig, to: 300)
        XCTAssertNotEqual(rig.bar.accessChip.fit, .full, "precondition")
        XCTAssertEqual(rig.bar.accessChip.accessibilityLabel(), "Device access")
        XCTAssertEqual(rig.bar.accessChip.accessibilityValue() as? String, "Kept on this Mac")
    }

    // MARK: The popover

    func testPressingTheChipOpensThePopoverAndPressingAgainClosesIt() throws {
        let rig = makeRig(session: DSS.session("gate", access: .read, action: .keep), visible: true)
        XCTAssertNil(rig.bar.accessPopover)

        rig.bar.accessChip.performClick(nil)

        let popover = try XCTUnwrap(rig.bar.accessPopover, "pressing the chip opens the popover")
        XCTAssertTrue(popover.isShown)
        XCTAssertEqual(popover.controller.lineTexts.first, "Your devices can read this session")

        rig.bar.accessChip.performClick(nil)
        XCTAssertFalse(popover.isShown)
    }

    func testOpeningThePopoverNeedsNoGate() {
        // Opening is not a loosening: a press with no event behind it (VoiceOver off) still opens it.
        let rig = makeRig(session: DSS.session("gate", access: .macOnly, action: .share), visible: true)
        XCTAssertTrue(rig.bar.accessChip.accessibilityPerformPress())
        XCTAssertNotNil(rig.bar.accessPopover)
        XCTAssertTrue(rig.transport.sentNothingButGets)
    }

    func testTheOpenPopoverFollowsTheStoreWithoutReopening() throws {
        let rig = makeRig(session: DSS.session("gate", access: .read, action: .keep), visible: true)
        rig.bar.toggleAccessPopover()
        let popover = try XCTUnwrap(rig.bar.accessPopover)
        XCTAssertEqual(popover.controller.lineTexts.first, "Your devices can read this session", "precondition")

        DSS.push(DSS.state([DSS.session("gate", access: .send, shared: .byYou, action: .keep, sharedAt: DSS.date(12, 4, 9, 30))]),
                 to: rig.store)

        DSS.waitUntil { popover.controller.lineTexts.first == "Your devices can read and send here" }
        XCTAssertTrue(popover.isShown, "the same popover, still open")
        XCTAssertTrue(popover.controller.lineTexts.contains { $0.hasPrefix("Shared with your devices by you") })
        XCTAssertTrue(rig.bar.accessPopover === popover)
    }

    func testThePopoverClosesWhenTheSessionLosesItsEntry() throws {
        let rig = makeRig(session: DSS.session("gate", access: .read, action: .keep), visible: true)
        rig.bar.toggleAccessPopover()
        let popover = try XCTUnwrap(rig.bar.accessPopover)

        DSS.push(DSS.state([]), to: rig.store)

        DSS.waitUntil { !popover.isShown }
        XCTAssertTrue(rig.bar.accessChip.isHidden)
    }

    // MARK: Popover contents and order

    private typealias Hosted = (controller: AccessPopoverController, window: NSWindow, transport: DSSTransport,
                                store: DeviceSharingStore, clock: DSSClock)

    /// The popover for `session`, in a window, on a store holding it. The gate reads `clock` (turn it by hand
    /// for the confirmation's arm delay) and the popover's times use the fixed calendar, never the Mac's zone.
    private func hosted(_ session: SessionSharingWire, presence: [String] = [], uplink: Bool = true,
                        health: SharingHealth = .ok, available: SharingAvailable = .yes, voiceOver: Bool = false) -> Hosted {
        let window = GestureFixtures.offscreenWindow(size: NSSize(width: 480, height: 600))
        windows.append(window)
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state([session], available: available, health: health, uplink: uplink))
        let clock = DSSClock()
        let controller = AccessPopoverController(tag: session.tag, store: store, presence: { presence },
                                                 gate: DSS.gate(voiceOver: voiceOver, clock: clock), now: { DSS.now },
                                                 calendar: DSS.calendar)
        DSS.host(controller.view, in: window)
        keepAlive += [transport, store, controller]
        return (controller, window, transport, store, clock)
    }

    func testThePopoverLinesAreAccessibilityElementsInOrderWithTheButtonAfter() throws {
        let session = DSS.session("gate", access: .macOnly, action: .share,
                                  blockers: [.init(code: .keptByYou, at: DSS.date(12, 4, 8, 0)),
                                             .init(code: .protectedRepo, repo: "admin-portal")])
        let h = hosted(session, presence: ["iPhone"], uplink: false)
        let expected = AccessCopy.popoverLines(session, presence: ["iPhone"], uplinkConnected: false, now: DSS.now, calendar: DSS.calendar)
        XCTAssertEqual(h.controller.lineTexts.count, expected.count)
        XCTAssertEqual(h.controller.lineTexts.first, "Kept on this Mac", "the headline leads")
        XCTAssertEqual(h.controller.lineTexts, expected)

        let ordered = h.controller.orderedViews
        XCTAssertEqual(ordered.count, h.controller.lineTexts.count + 1, "every line, then the one action")
        for (index, text) in h.controller.lineTexts.enumerated() {
            let field = try XCTUnwrap(ordered[index] as? NSTextField, "line \(index) is a text field")
            XCTAssertEqual(field.stringValue, text, "line \(index) is in order")
            XCTAssertTrue(field.isAccessibilityElement(), "line \(index) is its own accessibility element")
            XCTAssertEqual(field.accessibilityLabel(), text, "line \(index) reads as itself")
        }
        XCTAssertTrue(ordered.last is NSButton, "the button comes after the lines")
        XCTAssertTrue(ordered.last === h.controller.actionButton)
        XCTAssertEqual(h.controller.lineTexts.filter { $0.contains("protected repository") }.count, 1, "a later blocker is listed too")
    }

    func testThePopoverLinesOfAnOpenSessionComeInTheDocumentedOrder() {
        let session = DSS.session("gate", access: .read, shared: .byDefault, action: .keep,
                                  marks: [.init(code: .seeded)], sendBlockers: [.focusSwitchOff])
        let h = hosted(session, presence: ["iPhone", "iPad"], uplink: false)
        XCTAssertEqual(h.controller.lineTexts, [
            "Your devices can read this session",
            "Shared by default.",
            "Marked: started with context from another session.",
            "Devices can't send here: messages from devices are switched off for this focus.",
            "iPhone and iPad are open here.",
            AccessCopy.uplinkLine,
        ])
    }

    func testASessionWithNothingToOfferHasNoButton() {
        let h = hosted(DSS.session("gate", access: .macOnly, action: .none, blockers: [.init(code: .protectedRepo, repo: "r")]))
        XCTAssertNil(h.controller.actionButton)
        XCTAssertFalse(h.controller.orderedViews.contains { $0 is NSButton })
    }

    func testARefusedShareShowsItsReasonUnderTheButton() throws {
        let h = hosted(DSS.session("gate", access: .macOnly, action: .share, blockers: [.init(code: .keptByYou)]))
        DSS.humanClick(try XCTUnwrap(h.controller.actionButton as? PersonPressButton), in: h.window, clock: h.clock)
        h.clock.passArmDelay()
        DSS.humanClick(try XCTUnwrap(h.controller.confirmShareButton), in: h.window, clock: h.clock)
        h.store.handle(DSS.result(try XCTUnwrap(h.transport.lastRequestId), ok: false, code: "not_overridable"))

        DSS.waitUntil { h.controller.noticeText != nil }

        XCTAssertEqual(h.controller.noticeText, "This session can't be shared from here.")
        XCTAssertTrue(h.controller.orderedViews.last is NSTextField, "the result line is under the action")
    }

    // MARK: The confirmation's production-shell sentence

    private func confirmationTexts(_ session: SessionSharingWire) throws -> [String] {
        let h = hosted(session)
        DSS.humanClick(try XCTUnwrap(h.controller.actionButton as? PersonPressButton), in: h.window, clock: h.clock)
        XCTAssertTrue(h.controller.isConfirming, "precondition")
        return h.controller.orderedViews.flatMap { view -> [String] in
            if let field = view as? NSTextField { return [field.stringValue] }
            return DSS.texts(in: view)
        }
    }

    func testTheConfirmationWarnsAboutAProductionShellExactlyWhenTheSessionTouchedOne() throws {
        let bold = "It contains output from a production shell."
        let rest = "Secrets, SSNs and dates of birth are masked; names and record numbers are not."
        let cases: [(String, SessionSharingWire, Bool)] = [
            ("blocker remote_shell", DSS.session("gate", action: .share, blockers: [.init(code: .remoteShell, env: "production")]), true),
            ("blocker remote_shell_following", DSS.session("gate", action: .share, blockers: [.init(code: .remoteShellFollowing)]), true),
            ("blocker from_remote_shell alone",
             DSS.session("gate", action: .share, blockers: [.init(code: .propagated, fromRemoteShell: true)]), true),
            ("mark remote_shell alone",
             DSS.session("gate", action: .share, blockers: [.init(code: .keptByYou)], marks: [.init(code: .remoteShell)]), true),
            ("mark from_remote_shell alone",
             DSS.session("gate", action: .share, blockers: [.init(code: .keptByYou)],
                         marks: [.init(code: .propagated, fromRemoteShell: true)]), true),
            ("a later blocker is the remote shell one",
             DSS.session("gate", action: .share, blockers: [.init(code: .keptByYou), .init(code: .remoteShell)]), true),
            ("kept by you, a seeded mark", DSS.session("gate", action: .share, blockers: [.init(code: .keptByYou)],
                                                       marks: [.init(code: .seeded)]), false),
            ("propagated without a remote shell", DSS.session("gate", action: .share,
                                                              blockers: [.init(code: .propagated, fromRemoteShell: false)]), false),
            ("no reasons at all", DSS.session("gate", action: .share), false),
        ]
        for (name, session, warns) in cases {
            let texts = try confirmationTexts(session)
            XCTAssertTrue(texts.contains("Share this session with your devices?"), "\(name): the title")
            XCTAssertTrue(texts.contains("Your iPhone and iPad will be able to open it, including its recent history (up to the last 20 turns)."),
                          "\(name): the body")
            XCTAssertEqual(texts.contains(bold), warns, "\(name): the production-shell sentence")
            XCTAssertEqual(texts.contains(rest), warns, "\(name): and what is masked")
        }
    }

    func testTheWarningIsTheSecondParagraphBoldThenTheMaskingNote() throws {
        let texts = try confirmationTexts(DSS.session("gate", action: .share, blockers: [.init(code: .remoteShell)]))
        let body = try XCTUnwrap(texts.firstIndex { $0.hasPrefix("Your iPhone and iPad") })
        XCTAssertEqual(texts[body + 1], "It contains output from a production shell.")
        XCTAssertEqual(texts[body + 2], "Secrets, SSNs and dates of birth are masked; names and record numbers are not.")
    }

    // MARK: The confirmation's Share is armed

    private let shareable = DSS.session("gate", access: .macOnly, action: .share, blockers: [.init(code: .keptByYou)])

    /// A popover on a shareable session with its confirmation open (the opening click was a person's single click).
    private func confirming(voiceOver: Bool = false) throws -> Hosted {
        let h = hosted(shareable, voiceOver: voiceOver)
        let open = try XCTUnwrap(h.controller.actionButton as? PersonPressButton)
        DSS.humanClick(open, in: h.window, clock: h.clock)
        XCTAssertTrue(h.controller.isConfirming, "precondition: the first press opens the confirmation")
        XCTAssertTrue(h.transport.sentNothingButGets, "precondition: opening sends nothing")
        return h
    }

    func testADoubleClickOnTheConfirmationsShareSendsNothingAndLeavesTheConfirmationOpen() throws {
        let h = try confirming()

        // The second click of a double-click on "Share with My Devices…": at once, and (a slow second click) later.
        DSS.humanClick(try XCTUnwrap(h.controller.confirmShareButton), in: h.window, clickCount: 2, clock: h.clock)
        XCTAssertTrue(h.transport.sentNothingButGets, "a second click straight after the first sends nothing")
        XCTAssertTrue(h.controller.isConfirming)

        h.clock.passArmDelay()
        DSS.humanClick(try XCTUnwrap(h.controller.confirmShareButton), in: h.window, clickCount: 2, clock: h.clock)
        XCTAssertTrue(h.transport.sentNothingButGets, "a multi-click never confirms, however late")
        XCTAssertTrue(h.controller.isConfirming, "the confirmation is still there for a deliberate click")

        DSS.humanClick(try XCTUnwrap(h.controller.confirmShareButton), in: h.window, clock: h.clock)
        XCTAssertEqual(h.transport.sessions, [.init(tag: "gate", action: .share, gesture: .click)])
    }

    func testAPressBeforeTheArmDelaySendsNothing() throws {
        let h = try confirming()

        DSS.humanClick(try XCTUnwrap(h.controller.confirmShareButton), in: h.window, clock: h.clock)
        h.clock.advance(SharingGate.armDelay - 0.1)
        DSS.humanClick(try XCTUnwrap(h.controller.confirmShareButton), in: h.window, clock: h.clock)
        DSS.humanSpace(try XCTUnwrap(h.controller.confirmShareButton), in: h.window, clock: h.clock)

        XCTAssertTrue(h.transport.sentNothingButGets, "a click or key before the delay is not a decision")
        XCTAssertTrue(h.controller.isConfirming)
    }

    func testAfterTheArmDelayOneSingleClickSharesOnceWithAClickGesture() throws {
        let h = try confirming()
        h.clock.passArmDelay()

        DSS.humanClick(try XCTUnwrap(h.controller.confirmShareButton), in: h.window, clock: h.clock)

        XCTAssertEqual(h.transport.sessions, [.init(tag: "gate", action: .share, gesture: .click)], "exactly once")
        XCTAssertFalse(h.controller.isConfirming)
    }

    func testAfterTheArmDelayASpacePressSharesWithAKeyGesture() throws {
        let h = try confirming()
        h.clock.passArmDelay()

        DSS.humanSpace(try XCTUnwrap(h.controller.confirmShareButton), in: h.window, clock: h.clock)

        XCTAssertEqual(h.transport.sessions, [.init(tag: "gate", action: .share, gesture: .key)])
    }

    func testAfterTheArmDelayAVoiceOverPressSharesWithAVoiceoverGestureAndWithVoiceOverOffSendsNothing() throws {
        let on = try confirming(voiceOver: true)
        on.clock.passArmDelay()
        XCTAssertTrue(try XCTUnwrap(on.controller.confirmShareButton).accessibilityPerformPress())
        XCTAssertEqual(on.transport.sessions, [.init(tag: "gate", action: .share, gesture: .voiceover)])

        let off = try confirming(voiceOver: false)
        off.clock.passArmDelay()
        XCTAssertTrue(try XCTUnwrap(off.controller.confirmShareButton).accessibilityPerformPress())
        XCTAssertTrue(off.transport.sentNothingButGets, "an Accessibility press with VoiceOver off sends nothing, armed or not")
        XCTAssertTrue(off.controller.isConfirming)
    }

    func testTheConfirmationsShareDoesNotSitWhereTheOpeningButtonWas() throws {
        let h = hosted(shareable)
        let root = h.controller.view
        root.layoutSubtreeIfNeeded()
        let opener = try XCTUnwrap(h.controller.actionButton)
        let openerFrame = root.convert(opener.bounds, from: opener)
        XCTAssertFalse(openerFrame.isEmpty, "precondition: the opening button has been laid out")

        DSS.humanClick(try XCTUnwrap(opener as? PersonPressButton), in: h.window, clock: h.clock)
        root.layoutSubtreeIfNeeded()
        let share = try XCTUnwrap(h.controller.confirmShareButton)
        let cancel = try XCTUnwrap(h.controller.cancelButton)
        let shareFrame = root.convert(share.bounds, from: share)
        let cancelFrame = root.convert(cancel.bounds, from: cancel)

        XCTAssertFalse(shareFrame.intersects(openerFrame), "the second click of a double-click must not land on Share")
        XCTAssertFalse(shareFrame.isEmpty)
        XCTAssertEqual(root.bounds.width, AccessPopoverController.width, accuracy: 0.5)
        XCTAssertEqual(root.bounds.width, 320, accuracy: 0.5)
        for (name, frame) in [("Share", shareFrame), ("Cancel", cancelFrame)] {
            XCTAssertTrue(root.bounds.contains(frame), "\(name) is inside the popover's width: \(frame) in \(root.bounds)")
        }
        XCTAssertFalse(shareFrame.intersects(cancelFrame), "and Share does not sit on Cancel")
    }

    // MARK: Health and Keep

    func testTheNotSavedLineShowsExactlyWhenTheDaemonSaysNotSaved() {
        let session = DSS.session("gate", access: .read, action: .keep)
        for health in [SharingHealth.ok, .sensitiveListUnreadable, .sharingChoicesUnreadable, .notSaved, .unknown] {
            let h = hosted(session, health: health)
            let count = h.controller.lineTexts.filter { $0 == AccessCopy.notSavedLine }.count
            XCTAssertEqual(count, health == .notSaved ? 1 : 0, "health \(health): the not-saved line")
        }
    }

    func testTheNotSavedLineAppearsWhenAnOpenPopoverLearnsTheChoiceWasNotSaved() {
        let session = DSS.session("gate", access: .read, action: .keep)
        let h = hosted(session)
        XCTAssertFalse(h.controller.lineTexts.contains(AccessCopy.notSavedLine), "precondition")

        DSS.push(DSS.state([session], health: .notSaved), to: h.store)

        DSS.waitUntil { h.controller.lineTexts.contains(AccessCopy.notSavedLine) }
    }

    func testKeepIsThereAndWorksWhateverTheHealthAndAvailability() throws {
        let session = DSS.session("gate", access: .read, shared: .byYou, action: .keep)
        for health in [SharingHealth.ok, .sensitiveListUnreadable, .sharingChoicesUnreadable, .notSaved, .unknown] {
            for available in [SharingAvailable.yes, .workEgress, .noUplink, .unknown] {
                let h = hosted(session, health: health, available: available)
                let keep = try XCTUnwrap(h.controller.actionButton, "Keep is offered (health \(health), available \(available))")
                XCTAssertEqual(keep.title, AccessCopy.keepButton)
                XCTAssertTrue(keep.isEnabled, "health \(health), available \(available)")

                keep.performClick(nil)

                XCTAssertEqual(h.transport.sessions, [.init(tag: "gate", action: .keep, gesture: nil)],
                               "Keep sends at once, with no gesture (health \(health), available \(available))")
            }
        }
    }

    // MARK: The chip's keys

    private final class ActionCounter: NSObject {
        var count = 0
        @objc func fire() { count += 1 }
    }

    func testTheChipPressesOnReturnAndKeypadEnter() {
        let window = GestureFixtures.offscreenWindow(size: NSSize(width: 300, height: 100))
        windows.append(window)
        let chip = AccessChip()
        chip.frame = NSRect(x: 10, y: 10, width: 140, height: AccessChip.height)
        window.contentView!.addSubview(chip)
        chip.apply(DSS.session("gate", access: .read, action: .keep))
        chip.setFit(.full)
        let counter = ActionCounter()
        keepAlive.append(counter)
        chip.target = counter
        chip.action = #selector(ActionCounter.fire)

        chip.keyDown(with: GestureFixtures.key(in: window, characters: "\r", keyCode: 36))
        XCTAssertEqual(counter.count, 1, "Return presses the chip")
        chip.keyDown(with: GestureFixtures.key(in: window, characters: "\u{3}", keyCode: 76))
        XCTAssertEqual(counter.count, 2, "keypad Enter presses the chip")
    }

    // MARK: The sidebar lock

    private func makeRow(kept: Bool) -> NavTabItem {
        let focus = Focus(id: "11111111-aaaa", agentTag: "cody", projectPath: "/Users/hammer/Code/nostromo",
                          isBuiltIn: false, org: "Carefeed")
        let item = NavTabItem(focus: focus, label: "Cody in Nostromo", secondary: "main", indented: false)
        item.frame = NSRect(x: 0, y: 0, width: Theme.sidebarWidth, height: Theme.navItemHeight)
        item.keptOnThisMac = kept
        item.layoutSubtreeIfNeeded()
        return item
    }

    private func lockViews(in view: NSView) -> [NSView] {
        var found: [NSView] = []
        for sub in view.subviews {
            if sub.accessibilityLabel() == "Kept on this Mac" { found.append(sub) }
            found += lockViews(in: sub)
        }
        return found
    }

    private func isVisible(_ view: NSView, within root: NSView) -> Bool {
        var v: NSView? = view
        while let current = v, current !== root.superview {
            if current.isHidden { return false }
            v = current.superview
        }
        return true
    }

    func testAKeptRowShowsTheLockSpokenAsKeptOnThisMac() throws {
        let item = makeRow(kept: true)
        XCTAssertTrue(item.showsKeptLock)
        let lock = try XCTUnwrap(lockViews(in: item).first, "the row has a view labelled Kept on this Mac")
        XCTAssertTrue(isVisible(lock, within: item), "and it is on screen")
        XCTAssertEqual(lock.accessibilityRole(), .image)
    }

    func testAKeptRowShowsTheLockOnlyWhenTheStoreSaysSo() {
        XCTAssertFalse(makeRow(kept: false).showsKeptLock)
        XCTAssertTrue(lockViews(in: makeRow(kept: false)).isEmpty, "no lock on a row that is not kept")

        let item = makeRow(kept: true)
        item.keptOnThisMac = false
        item.layoutSubtreeIfNeeded()
        XCTAssertTrue(lockViews(in: item).filter { isVisible($0, within: item) }.isEmpty, "the lock goes when the session opens")
    }

    func testTheLockSitsBesideTheEnvironmentBadgesNotInsteadOfThem() {
        let item = makeRow(kept: true)
        item.environments = ["production"]
        item.layoutSubtreeIfNeeded()
        XCTAssertEqual(item.environmentBadgeTexts, ["production"])
        XCTAssertFalse(lockViews(in: item).isEmpty)
    }
}
