import XCTest
import AppKit

// The command card for a person who uses the keyboard or VoiceOver, and what app-control can see of it (M2-12).
//
// Contract in brief:
//   * The card takes the keyboard. Return and Space open the review; ⌃Return runs at once under the same rule as
//     ⌘+click (visible in full: otherwise nothing is sent and the card says why); ⇧, ⌘ and ⌥ with Return do not
//     run or review; a held key does nothing; ⌘C copies the command.
//   * VoiceOver reads "Command offered by <agent>, runs in <directory>: <command>". Its default action is "Review
//     and run" and only reviews; its one custom action, "Run now", runs under the ⌘+click rule. A card with no run
//     control has neither.
//   * Both actions work only with VoiceOver on, and never while app-control runs a request. They are not judged by
//     the app's current event (which an Accessibility press from another process can arrive under): with
//     VoiceOver off they are refused and reported, even right after a person's click in the window.
//   * The run icon is not an accessibility element and app-control cannot find or press it; the card's own text
//     stays readable.

final class CommandOfferAccessibilityTests: RunCommandTestCase {

    private typealias Fx = CardOfferFixtures

    // MARK: Keyboard

    func testM2_12_theCardTakesTheKeyboard() {
        let rig = makeOfferCard()

        XCTAssertTrue(rig.card.acceptsFirstResponder)
        XCTAssertTrue(rig.window.makeFirstResponder(rig.card))
        XCTAssertTrue(rig.window.firstResponder === rig.card)
    }

    func testM2_12_returnAndSpaceOpenTheReviewOnceAndStartNothing() {
        let keys: [(name: String, code: UInt16, characters: String)] = [("Return", 36, "\r"), ("Space", 49, " ")]
        for key in keys {
            let rig = makeOfferCard()

            rig.card.keyDown(with: rig.key(key.code, key.characters))

            XCTAssertEqual(rig.log.reviews.count, 1, "\(key.name) opens the review")
            XCTAssertTrue(RunViews.sameBytes(rig.log.reviews.first?.command ?? "", Fx.command), key.name)
            XCTAssertTrue(rig.sent.frames.isEmpty, "\(key.name) sends nothing: \(rig.sent.frames)")
        }
    }

    func testM2_12_theKeypadEnterOpensTheReviewToo() {
        let rig = makeOfferCard()

        rig.card.keyDown(with: rig.key(76, "\r", [.numericPad]))

        XCTAssertEqual(rig.log.reviews.count, 1)
        XCTAssertTrue(rig.sent.frames.isEmpty)
    }

    func testM2_12_controlReturnRunsAtOnceWhenTheCommandIsVisibleInFull() throws {
        let rig = makeOfferCard()

        rig.card.keyDown(with: rig.key(36, "\r", [.control]))

        XCTAssertEqual(rig.sent.frames.count, 1, "\(rig.sent.frames)")
        let start = try XCTUnwrap(rig.sent.cardOfferStarts.first)
        XCTAssertEqual(start.offerId, Fx.offerId)
        XCTAssertEqual(start.sha256, Fx.sha256(Fx.command))
        XCTAssertEqual(start.gesture, .cmdRun)
        XCTAssertEqual(start.tag, Fx.tag)
        XCTAssertTrue(rig.log.reviews.isEmpty, "⌃Return runs; it does not review")
    }

    func testM2_12_controlReturnOnACommandNotVisibleInFullSendsNothingAndSaysWhy() {
        let command = Fx.lines(7)
        let rig = makeOfferCard(offers: [Fx.offer(command: command)], call: Fx.call(command: command))

        rig.card.keyDown(with: rig.key(36, "\r", [.control]))

        XCTAssertTrue(rig.sent.frames.isEmpty, "\(rig.sent.frames)")
        XCTAssertFalse(rig.card.statusText.isEmpty)
        XCTAssertTrue(rig.card.statusText.hasPrefix("Review first"), rig.card.statusText)
        XCTAssertTrue(rig.log.reviews.isEmpty)
    }

    func testM2_12_otherModifiersWithReturnOrSpaceNeitherRunNorReview() {
        let combinations: [(name: String, code: UInt16, characters: String, modifiers: NSEvent.ModifierFlags)] = [
            ("\u{21E7}Return", 36, "\r", [.shift]), ("\u{2318}Return", 36, "\r", [.command]),
            ("\u{2325}Return", 36, "\r", [.option]), ("\u{2303}\u{21E7}Return", 36, "\r", [.control, .shift]),
            ("\u{2303}\u{2325}Return", 36, "\r", [.control, .option]), ("\u{2303}\u{2318}Return", 36, "\r", [.control, .command]),
            ("\u{21E7}Space", 49, " ", [.shift]), ("\u{2318}Space", 49, " ", [.command]),
            ("\u{2303}Space", 49, " ", [.control]), ("\u{2325}Space", 49, " ", [.option]),
        ]
        for combination in combinations {
            let rig = makeOfferCard()

            rig.card.keyDown(with: rig.key(combination.code, combination.characters, combination.modifiers))

            rig.assertNothingHappened("for \(combination.name)")
        }
    }

    func testM2_12_aHeldKeyDoesNothingAndIsNotARefusal() {
        let rig = makeOfferCard()

        rig.card.keyDown(with: rig.key(36, "\r", [.control], isARepeat: true))
        rig.card.keyDown(with: rig.key(36, "\r", isARepeat: true))
        rig.card.keyDown(with: rig.key(49, " ", isARepeat: true))

        rig.assertNothingHappened("for a key repeat")
    }

    func testM2_12_keysDoNothingOnACardWithNoRunControl() {
        let rig = makeOfferCard(offers: [Fx.offer(state: .expired)])

        rig.card.keyDown(with: rig.key(36, "\r", [.control]))
        rig.card.keyDown(with: rig.key(36, "\r"))
        rig.card.keyDown(with: rig.key(49, " "))

        rig.assertNothingHappened("on an expired offer")
    }

    func testM2_12_commandCWithTheCardFocusedCopiesTheCommandBytes() {
        let rig = makeOfferCard()
        XCTAssertTrue(rig.window.makeFirstResponder(rig.card), "harness")

        let handled = rig.card.performKeyEquivalent(with: rig.key(8, "c", [.command]))

        XCTAssertTrue(handled)
        XCTAssertEqual(rig.log.copies.count, 1)
        XCTAssertTrue(RunViews.sameBytes(rig.log.copies.first ?? "", Fx.command))
        XCTAssertTrue(rig.sent.frames.isEmpty)
    }

    func testM2_12_commandCDoesNotCopyWhenTheCardIsNotFocused() {
        let rig = makeOfferCard()
        XCTAssertFalse(rig.window.firstResponder === rig.card, "harness")

        _ = rig.card.performKeyEquivalent(with: rig.key(8, "c", [.command]))

        XCTAssertTrue(rig.log.copies.isEmpty, "another view's \u{2318}C is not this card's")
    }

    func testM2_12_otherCommandKeysAreNotCopy() {
        let rig = makeOfferCard()
        XCTAssertTrue(rig.window.makeFirstResponder(rig.card), "harness")

        _ = rig.card.performKeyEquivalent(with: rig.key(8, "c", [.command, .shift]))
        _ = rig.card.performKeyEquivalent(with: rig.key(8, "c", [.command, .option]))
        _ = rig.card.performKeyEquivalent(with: rig.key(8, "c", []))
        _ = rig.card.performKeyEquivalent(with: rig.key(9, "v", [.command]))

        XCTAssertTrue(rig.log.copies.isEmpty)
    }

    func testM2_12_editCopyCopiesTheCommandBytes() {
        let rig = makeOfferCard()

        rig.card.copy(nil)

        XCTAssertEqual(rig.log.copies.count, 1)
        XCTAssertTrue(RunViews.sameBytes(rig.log.copies.first ?? "", Fx.command))
    }

    func testM2_12_commandCCopiesTheCallsOwnInputOnACardWithNoRecord() {
        let rig = makeOfferCard(offers: nil)
        XCTAssertTrue(rig.window.makeFirstResponder(rig.card), "harness")

        XCTAssertTrue(rig.card.performKeyEquivalent(with: rig.key(8, "c", [.command])))

        XCTAssertTrue(rig.log.copies.first?.contains("git status") == true, "\(rig.log.copies)")
    }

    // MARK: VoiceOver: what it reads

    func testM2_12_voiceOverReadsWhoOfferedTheCommandWhereItRunsAndTheCommand() {
        let rig = makeOfferCard()

        XCTAssertEqual(rig.card.accessibilityLabel(),
                       "Command offered by cody, runs in /Users/example/Code/project: git status\n    git log -3")
        XCTAssertTrue(rig.card.isAccessibilityElement())
    }

    func testM2_12_theCommandStaysReadableOnACardWithNoRecord() {
        let rig = makeOfferCard(offers: nil)

        XCTAssertTrue(rig.card.accessibilityLabel()?.contains("git status") == true, rig.card.accessibilityLabel() ?? "nil")
    }

    func testM2_12_aHiddenCharacterIsReadAsItsBadgeNotLeftOut() {
        let command = "echo a\u{202E}b"
        let rig = makeOfferCard(offers: [Fx.offer(command: command)], call: Fx.call(command: command))

        XCTAssertTrue(rig.card.accessibilityLabel()?.contains("\u{2039}U+202E\u{203A}") == true, rig.card.accessibilityLabel() ?? "nil")
    }

    func testM2_12_theCardsTextStaysReadableToAppControlWhileTheRunIconIsWithheld() throws {
        let rig = makeOfferCard()
        let label = try XCTUnwrap(RunViews.label("command-offer-command", in: rig.card))

        XCTAssertFalse(AppControlAX.isWithheld(rig.card, allowsSynthetic: false), "the card is conversation content")
        XCTAssertFalse(AppControlAX.isWithheld(label, allowsSynthetic: false), "so is the command text")
        XCTAssertTrue(AppControlAX.text(of: label, allowsSynthetic: false)?.contains("git status") == true)
        XCTAssertTrue(rig.card.accessibilityLabel()?.contains("git status") == true)
    }

    // MARK: VoiceOver: the default action reviews

    func testM2_12_theDefaultActionIsReviewAndRunAndOnlyReviews() {
        let rig = makeOfferCard(voiceOver: true)

        XCTAssertEqual(rig.card.accessibilityActionDescription(.press), "Review and run")
        XCTAssertTrue(rig.card.accessibilityActionNames().contains(.press))

        XCTAssertTrue(rig.card.accessibilityPerformPress())

        XCTAssertEqual(rig.log.reviews.count, 1)
        XCTAssertTrue(RunViews.sameBytes(rig.log.reviews.first?.command ?? "", Fx.command))
        XCTAssertTrue(rig.sent.frames.isEmpty, "the default action never sends a start: \(rig.sent.frames)")
    }

    func testM2_12_theDefaultActionWithVoiceOverOffOpensNothingAndIsReportedEvenRightAfterAPersonsClick() {
        let rig = makeOfferCard(voiceOver: false)

        makeCurrent(rig.mouse(.leftMouseUp))
        XCTAssertFalse(rig.card.accessibilityPerformPress())

        XCTAssertTrue(rig.log.reviews.isEmpty)
        XCTAssertEqual(rig.sent.anyStartCount, 0)
        XCTAssertEqual(rig.sent.refusalReports, [.run])
    }

    func testM2_12_theDefaultActionIsRefusedAndReportedWhileAppControlRunsARequestEvenWithVoiceOverOn() {
        let rig = makeOfferCard(voiceOver: true)

        rig.asAppControl { XCTAssertFalse(rig.card.accessibilityPerformPress()) }

        XCTAssertTrue(rig.log.reviews.isEmpty)
        XCTAssertEqual(rig.sent.anyStartCount, 0)
        XCTAssertEqual(rig.sent.refusalReports, [.run])
    }

    func testM2_12_theDefaultActionNeverRunsEvenForACommandThatIsVisibleInFull() {
        let rig = makeOfferCard(voiceOver: true)

        for _ in 0..<3 {
            makeCurrent(rig.mouse(.leftMouseUp))
            _ = rig.card.accessibilityPerformPress()
        }

        XCTAssertEqual(rig.sent.anyStartCount, 0)
    }

    func testM2_12_aCardWithNoRunControlHasNoDefaultActionAndNoRunNow() {
        for state in [CommandOfferState.expired, .replaced, .notRunnableHere, .expiredSession, .disabled] {
            let rig = makeOfferCard(offers: [Fx.offer(state: state)])

            XCTAssertTrue(rig.card.accessibilityActionNames().isEmpty, "\(state)")
            XCTAssertFalse(rig.card.accessibilityPerformPress(), "\(state)")
            XCTAssertTrue((rig.card.accessibilityCustomActions() ?? []).isEmpty, "\(state)")
            rig.assertNothingHappened("for \(state)")
        }
    }

    // MARK: VoiceOver: Run now

    func testM2_12_runNowIsTheOnlyCustomAction() {
        let rig = makeOfferCard()

        XCTAssertEqual(rig.card.accessibilityCustomActions()?.map(\.name), ["Run now"])
    }

    func testM2_12_runNowWithVoiceOverOnRunsAnEligibleCommandOnce() throws {
        let rig = makeOfferCard(voiceOver: true)
        let action = try XCTUnwrap(rig.card.accessibilityCustomActions()?.first { $0.name == "Run now" })

        makeCurrent(rig.mouse(.leftMouseUp))
        XCTAssertEqual(action.handler?(), true)

        XCTAssertEqual(rig.sent.frames.count, 1, "\(rig.sent.frames)")
        let start = try XCTUnwrap(rig.sent.cardOfferStarts.first)
        XCTAssertEqual(start.gesture, .cmdRun)
        XCTAssertEqual(start.offerId, Fx.offerId)
        XCTAssertEqual(start.sha256, Fx.sha256(Fx.command))
        XCTAssertTrue(rig.log.reviews.isEmpty)
    }

    func testM2_12_runNowOnACommandNotVisibleInFullSendsNothingAndSaysWhy() throws {
        let command = Fx.lines(7)
        let rig = makeOfferCard(offers: [Fx.offer(command: command)], call: Fx.call(command: command), voiceOver: true)
        let action = try XCTUnwrap(rig.card.accessibilityCustomActions()?.first { $0.name == "Run now" })

        makeCurrent(rig.mouse(.leftMouseUp))
        XCTAssertEqual(action.handler?(), false)

        XCTAssertTrue(rig.sent.frames.isEmpty, "\(rig.sent.frames)")
        XCTAssertTrue(rig.card.statusText.hasPrefix("Review first"), rig.card.statusText)
    }

    func testM2_12_runNowWithVoiceOverOffAndNoPersonsEventSendsNothingAndIsReported() throws {
        let rig = makeOfferCard(voiceOver: false)
        let action = try XCTUnwrap(rig.card.accessibilityCustomActions()?.first { $0.name == "Run now" })

        // An Accessibility press from another process arrives with no event of a person's: here, only an old one.
        makeCurrent(rig.mouse(.leftMouseUp, age: 10))
        XCTAssertEqual(action.handler?(), false)

        XCTAssertEqual(rig.sent.anyStartCount, 0)
        XCTAssertEqual(rig.sent.refusalReports.count, 1)
        XCTAssertTrue(rig.log.reviews.isEmpty)
    }

    func testM2_12_runNowWithVoiceOverOffSendsNothingAndIsReportedEvenWhenAFreshPersonsClickIsTheCurrentEvent() throws {
        let rig = makeOfferCard(voiceOver: false)
        let action = try XCTUnwrap(rig.card.accessibilityCustomActions()?.first { $0.name == "Run now" })

        // Another process's Accessibility press arrives while the last real event of the app is a person's click.
        makeCurrent(rig.mouse(.leftMouseUp))
        XCTAssertEqual(action.handler?(), false)

        XCTAssertEqual(rig.sent.anyStartCount, 0, "\(rig.sent.frames)")
        XCTAssertTrue(rig.log.reviews.isEmpty)
        XCTAssertEqual(rig.sent.refusalReports, [.run])
    }

    func testM2_12_runNowIsRefusedAndReportedWhileAppControlRunsARequestEvenWithVoiceOverOn() throws {
        let rig = makeOfferCard(voiceOver: true)
        let action = try XCTUnwrap(rig.card.accessibilityCustomActions()?.first { $0.name == "Run now" })

        rig.asAppControl { XCTAssertEqual(action.handler?(), false) }

        XCTAssertEqual(rig.sent.anyStartCount, 0, "\(rig.sent.frames)")
        XCTAssertEqual(rig.sent.refusalReports, [.run])
    }

    func testM2_12_runNowWithVoiceOverOnWorksWithNoEventOfAPersonsAtAll() throws {
        let rig = makeOfferCard(voiceOver: true)
        let action = try XCTUnwrap(rig.card.accessibilityCustomActions()?.first { $0.name == "Run now" })

        XCTAssertEqual(action.handler?(), true)

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "\(rig.sent.frames)")
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    // MARK: The run icon

    func testM2_12_theRunIconIsNotAnAccessibilityElementAndAppControlCannotFindIt() {
        let rig = makeOfferCard()

        XCTAssertFalse(rig.icon.isAccessibilityElement())
        XCTAssertTrue(AppControlAX.isWithheldRoot(rig.icon))
        XCTAssertTrue(AppControlAX.isWithheld(rig.icon, allowsSynthetic: false))
        XCTAssertEqual(AppControlAX.withheldText(for: rig.icon), AppControlAX.runOutputHiddenText)
    }

    func testM2_12_theQAInstanceStillReadsTheRunIconButItIsNeverAnAccessibilityElement() {
        let rig = makeOfferCard()

        XCTAssertFalse(AppControlAX.isWithheld(rig.icon, allowsSynthetic: true), "a QA build keeps everything readable")
        XCTAssertFalse(rig.icon.isAccessibilityElement())
    }

    // MARK: VoiceOver's Run now: not held to the command being in view (it reads the command aloud)

    private func runNowAction(_ rig: OfferCardRig) throws -> NSAccessibilityCustomAction {
        try XCTUnwrap(rig.card.accessibilityCustomActions()?.first { $0.name == "Run now" })
    }

    private func scrolledCard(voiceOver: Bool, viewport: (OfferCardRig) -> CGFloat) -> OfferCardRig {
        let command = Fx.lines(6)
        let rig = makeOfferCard(offers: [Fx.offer(command: command)], call: Fx.call(command: command),
                                voiceOver: voiceOver, settle: false,
                                scroll: OfferCardScroll(viewport: 800, documentHeight: 2000, cardTop: 20))
        rig.setViewportHeight(viewport(rig))
        rig.advance(CommandOfferStore.renderGuardInterval)
        return rig
    }

    func testM2_12_runNowWithVoiceOverOnStillRunsACommandCutOffByTheScrollView() throws {
        let rig = scrolledCard(voiceOver: true) { $0.iconFrameInDocument.maxY + 6 }
        let action = try runNowAction(rig)
        XCTAssertLessThan(rig.scrollView!.contentView.bounds.height, rig.cardFrameInDocument.maxY, "harness: lines are cut off")

        XCTAssertEqual(action.handler?(), true)

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "\(rig.sent.frames)")
        XCTAssertEqual(rig.sent.cardOfferStarts.first?.gesture, .cmdRun)
        XCTAssertEqual(rig.card.statusText, "")
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    func testM2_12_runNowWithVoiceOverOnStillRunsWhenNoneOfTheCommandIsInView() throws {
        let rig = scrolledCard(voiceOver: true) { $0.iconFrameInDocument.minY + 6 }
        let action = try runNowAction(rig)

        XCTAssertEqual(action.handler?(), true)

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "\(rig.sent.frames)")
    }

    func testM2_12_runNowWithVoiceOverOnIsStillHeldToTheFirstSecondOfACardThatJustCameIntoView() throws {
        let rig = scrolledCard(voiceOver: true) { $0.iconFrameInDocument.maxY + 6 }
        let action = try runNowAction(rig)
        rig.moveCard(by: 20)

        XCTAssertEqual(action.handler?(), false)
        XCTAssertEqual(rig.sent.anyStartCount, 0)

        rig.advance(CommandOfferStore.renderGuardInterval)
        XCTAssertEqual(action.handler?(), true)
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1)
    }

    // MARK: What app-control cannot learn about what became of an offer

    private func strings(in value: Any) -> [String] {
        switch value {
        case let s as String: return [s]
        case let d as [String: Any]: return d.values.flatMap { strings(in: $0) }
        case let a as [Any]: return a.flatMap { strings(in: $0) }
        default: return []
        }
    }

    /// Everything app-control's accessibility walk and raw dump read over the card's window, in the real app.
    private func appControlReads(_ rig: OfferCardRig, allowsSynthetic: Bool = false) -> [String] {
        rig.relayout()
        let content = rig.window.contentView!
        let hits = AppControlAX.hits(under: content, in: rig.window, allowsSynthetic: allowsSynthetic).compactMap(\.text)
        return hits + strings(in: AppControlAX.dump(content, 0, allowsSynthetic: allowsSynthetic))
    }

    private func outcomeView(_ rig: OfferCardRig) throws -> CommandOfferOutcomeView {
        try XCTUnwrap(RunViews.first(CommandOfferOutcomeView.self, in: rig.card), "the card has an outcome container")
    }

    /// A ⌘+click run the daemon has accepted: a result card under the card, "Running".
    private func runningOffer() -> OfferCardRig {
        let rig = makeOfferCard()
        rig.commandClick()
        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
        rig.relayout()
        return rig
    }

    /// A run of the operator's edited text, begun from the card's review: "Edited before running".
    private func editedOffer() throws -> OfferCardRig {
        let rig = makeOfferCard()
        rig.shiftClick()
        let review = try XCTUnwrap(rig.log.reviews.first)
        let sheet = makeSheet(rig.runs, focusName: "Billing", cwd: review.cwd, initialText: review.command,
                              source: .offered(agent: review.agent, focus: "Billing"), offer: review, tag: review.tag)
        sheet.sheet.editor.typeAsPerson("git status --short-SECRET")
        sheet.sheet.performRun(event: RunEvents.human(in: sheet.window))
        rig.runs.daemonStartsLastOfferRequest(script: "git status --short-SECRET")
        rig.relayout()
        return rig
    }

    func testAppControlCannotReadTheResultCardsOfARunFromTheCard() throws {
        let rig = runningOffer()
        let result = try XCTUnwrap(rig.card.resultCardViews.first, "harness: a result card")
        let status = try XCTUnwrap(RunViews.label("run-card-status", in: result))
        XCTAssertEqual(status.stringValue, "Running", "harness")

        XCTAssertTrue(AppControlAX.isWithheld(result, allowsSynthetic: false))
        XCTAssertTrue(AppControlAX.isWithheld(status, allowsSynthetic: false))
        XCTAssertTrue(AppControlAX.isWithheld(result.stopButton, allowsSynthetic: false))
        XCTAssertNil(AppControlAX.text(of: status, allowsSynthetic: false))
        XCTAssertNil(AppControlAX.text(of: result.stopButton, allowsSynthetic: false))
        let read = appControlReads(rig)
        XCTAssertFalse(read.contains(AppControlAX.runOutputHiddenText), "no placeholder: the outcome is not there at all: \(read)")
        for text in ["Running", "Stop", "exit"] {
            XCTAssertFalse(read.contains { $0.contains(text) }, "app-control reads \(text.debugDescription): \(read)")
        }
    }

    func testAppControlCannotReadTheTextThatSaysWhyACardRefusedOrWhatTheDaemonRefused() throws {
        let command = Fx.lines(7)
        let rig = makeOfferCard(offers: [Fx.offer(command: command)], call: Fx.call(command: command))
        rig.commandClick()
        let reason = rig.card.statusText
        XCTAssertTrue(reason.hasPrefix("Review first"), "harness: \(reason)")
        let status = try XCTUnwrap(RunViews.label("command-offer-status", in: rig.card))
        XCTAssertEqual(status.stringValue, reason, "harness: the reason is drawn")

        XCTAssertTrue(AppControlAX.isWithheld(status, allowsSynthetic: false))
        XCTAssertNil(AppControlAX.text(of: status, allowsSynthetic: false))
        let read = appControlReads(rig)
        XCTAssertFalse(read.contains(AppControlAX.runOutputHiddenText), "no placeholder: the status is not there at all: \(read)")
        XCTAssertFalse(read.contains { $0.contains("Review first") }, "app-control reads the reason: \(read)")
    }

    func testAppControlCannotReadThatARunWasEditedBeforeRunning() throws {
        let rig = try editedOffer()
        let edited = try XCTUnwrap(RunViews.label("command-offer-edited", in: rig.card))
        XCTAssertEqual(edited.stringValue, "Edited before running", "harness")
        XCTAssertTrue(RunViews.isVisible(edited), "harness: it is on screen")

        XCTAssertTrue(AppControlAX.isWithheld(edited, allowsSynthetic: false))
        XCTAssertNil(AppControlAX.text(of: edited, allowsSynthetic: false))
        let read = appControlReads(rig)
        XCTAssertFalse(read.contains(AppControlAX.runOutputHiddenText), "no placeholder: \(read)")
        XCTAssertFalse(read.contains { $0.contains("Edited before") }, "app-control reads that it was edited: \(read)")
        XCTAssertFalse(read.contains { $0.contains("SECRET") }, "or what the operator ran instead: \(read)")
    }

    func testTheCommandTextAndTheCardStayReadableToAppControlWhileTheOutcomeIsWithheld() throws {
        let rig = runningOffer()
        let label = try XCTUnwrap(RunViews.label("command-offer-command", in: rig.card))

        XCTAssertFalse(AppControlAX.isWithheld(rig.card, allowsSynthetic: false))
        XCTAssertFalse(AppControlAX.isWithheld(label, allowsSynthetic: false))
        XCTAssertTrue(AppControlAX.text(of: label, allowsSynthetic: false)?.contains("git status") == true)
        let read = appControlReads(rig)
        XCTAssertTrue(read.contains { $0.contains("git status") && $0.contains("cody") },
                      "the card's own label (who offered it, the command) is readable: \(read)")
        XCTAssertFalse(read.contains(AppControlAX.runOutputHiddenText), "and the outcome leaves no entry: \(read)")
    }

    /// A fixed entry that showed up only once something happened would tell an agent that its offer was acted on:
    /// what app-control reads is the same with and without an outcome (frames aside).
    func testWhatAppControlReadsIsTheSameBeforeAndAfterTheOfferWasRunOrRefusedOrEdited() throws {
        let before = appControlReads(makeOfferCard())
        XCTAssertEqual(appControlReads(runningOffer()).sorted(), before.sorted(), "after a run")
        XCTAssertEqual(appControlReads(try editedOffer()).sorted(), before.sorted(), "after an edited run")
        let tall = Fx.lines(7)
        let refusedBefore = appControlReads(makeOfferCard(offers: [Fx.offer(command: tall)], call: Fx.call(command: tall)))
        let refused = makeOfferCard(offers: [Fx.offer(command: tall)], call: Fx.call(command: tall))
        refused.commandClick()
        XCTAssertEqual(appControlReads(refused).sorted(), refusedBefore.sorted(), "after a refusal")
    }

    func testTheQAInstanceReadsTheOutcomeOfAnOfferAsBefore() throws {
        let rig = try editedOffer()
        let result = try XCTUnwrap(rig.card.resultCardViews.first)
        let status = try XCTUnwrap(RunViews.label("run-card-status", in: result))
        let edited = try XCTUnwrap(RunViews.label("command-offer-edited", in: rig.card))

        let outcome = try outcomeView(rig)
        for view in [status, edited, result, outcome] as [NSView] {
            XCTAssertFalse(AppControlAX.isWithheld(view, allowsSynthetic: true), "\(type(of: view)): the QA instance reads it")
        }
        XCTAssertEqual(AppControlAX.text(of: status, allowsSynthetic: true), "Running")
        XCTAssertEqual(AppControlAX.text(of: edited, allowsSynthetic: true), "Edited before running")
        XCTAssertFalse(appControlReads(rig, allowsSynthetic: true).contains(AppControlAX.runOutputHiddenText),
                       "no fixed entry in the QA build")
    }

    func testVoiceOverStillReadsAndReachesEverythingInTheOutcome() throws {
        let rig = runningOffer()
        let outcome = try outcomeView(rig)
        let result = try XCTUnwrap(rig.card.resultCardViews.first)

        let children = try XCTUnwrap(rig.card.accessibilityChildren())
        XCTAssertTrue(children.contains { ($0 as AnyObject) === outcome }, "the outcome is one of the card's children")
        XCTAssertTrue(children.contains { ($0 as AnyObject) === rig.card.copyButton }, "and so is Copy")
        XCTAssertFalse(outcome.isAccessibilityElement(), "a plain container: VoiceOver goes through it to what it holds")
        XCTAssertTrue(result.isDescendant(of: outcome), "the result card is still in the card")
        XCTAssertTrue(result.stopButton.isDescendant(of: outcome), "Stop is still inside it")
        XCTAssertTrue(RunViews.isVisible(result.stopButton), "and shown")
        XCTAssertTrue(result.stopButton.isEnabled)
    }

    func testAClickStillReachesStopInsideTheOutcome() throws {
        let rig = runningOffer()
        let result = try XCTUnwrap(rig.card.resultCardViews.first)
        let stop = result.stopButton
        let parent = try XCTUnwrap(stop.superview)
        let point = try XCTUnwrap(parent.superview).convert(NSPoint(x: stop.bounds.midX, y: stop.bounds.midY), from: stop)

        let hit = parent.hitTest(point)

        XCTAssertTrue(hit === stop || hit?.isDescendant(of: stop) == true, "a click on Stop reaches it, got \(String(describing: hit))")
    }

    func testTheOutcomeContainerIsOnlyThereWhileThereIsSomethingToSay() throws {
        let rig = makeOfferCard()
        let outcome = try outcomeView(rig)
        XCTAssertFalse(rig.card.accessibilityChildren()?.contains { ($0 as AnyObject) === outcome } ?? false,
                       "nothing happened to the offer: no outcome for VoiceOver to stop at")
        XCTAssertTrue(outcome.isHidden)

        rig.commandClick()
        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)

        XCTAssertFalse(outcome.isHidden)
        XCTAssertTrue(rig.card.accessibilityChildren()?.contains { ($0 as AnyObject) === outcome } ?? false)
    }
}
