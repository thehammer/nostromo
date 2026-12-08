import XCTest
import AppKit

// What a gesture on an offered command's card does (slice 2b of Run Command), judged from outside: the frames
// that reached the daemon, what the card handed to its pane (a review sheet, a menu, a copy), and what the card says.
//
// Contract in brief (M2 criteria):
//   * M2-3  A plain click on the run icon, an option-click and shift+command together do nothing.
//   * M2-4  Shift+click opens the review sheet once, with the offered bytes and the SHA-256 of exactly those
//           bytes, and sends nothing. In the sheet nothing runs until Run; Run unedited sends the offer
//           (`shift_review`), Run edited sends the operator's own text naming the offer.
//   * M2-5  ⌘+click on a command visible in full sends exactly one `run_command_start` from the offer (`cmd_run`,
//           the hash of the shown text, no script); the daemon's answer becomes one result card under the card.
//   * M2-7  Every gesture acts only for a person: a synthetic or app-control-marked event, a stale event, a future-
//           stamped one and an Accessibility press with VoiceOver off send nothing, open nothing and are reported
//           to the daemon. A person's event, VoiceOver on, and the QA instance work.
//   * M2-8  Nothing in the first second the card is on screen (or after offers were switched back on, or the app
//           reconnected); a double-click is one gesture; a click acts on what was under the pointer at mouse-down
//           and at mouse-up inside the icon only.
//   * M2-9  Control+click pops up a menu of Copy and Review and Run… and never runs anything.
//   * A refusal from the daemon shows in plain words on the card that asked, and is never retried.

final class CommandOfferGestureTests: RunCommandTestCase {

    private typealias Fx = CardOfferFixtures

    // MARK: Helpers

    private func chooseMenuItem(_ rig: OfferCardRig, titled title: String) {
        guard let item = rig.card.makeMenu()?.items.first(where: { $0.title == title }), let action = item.action else {
            XCTFail("no menu item titled \(title)")
            return
        }
        _ = NSApp.sendAction(action, to: item.target, from: item)
    }

    private struct Op {
        let name: String
        /// Runs the command at once (⌘+click, ⌃Return) rather than opening the review.
        let runsNow: Bool
        /// An Accessibility action (VoiceOver's default action): it carries no event of a person's, so
        /// it works only while VoiceOver is on.
        var viaAccessibility = false
        let act: () -> Void
    }

    /// Every way a person acts on a card, each driven by an event `age` seconds old (negative: stamped in the future).
    private func operations(_ rig: OfferCardRig, age: TimeInterval = 0) -> [Op] {
        func current() { makeCurrent(rig.mouse(.leftMouseUp, age: age)) }
        return [
            Op(name: "Shift+click", runsNow: false) { rig.down([.shift]); rig.up([.shift], age: age) },
            Op(name: "\u{2318}+click", runsNow: true) { rig.down([.command]); rig.up([.command], age: age) },
            Op(name: "\u{2303}Return", runsNow: true) { rig.card.keyDown(with: rig.key(36, "\r", [.control], age: age)) },
            Op(name: "Return", runsNow: false) { rig.card.keyDown(with: rig.key(36, "\r", age: age)) },
            Op(name: "Space", runsNow: false) { rig.card.keyDown(with: rig.key(49, " ", age: age)) },
            Op(name: "VoiceOver default action", runsNow: false, viaAccessibility: true) {
                current()
                _ = rig.card.accessibilityPerformPress()
            },
            Op(name: "menu item Review and Run\u{2026}", runsNow: false) {
                current()
                self.chooseMenuItem(rig, titled: "Review and Run\u{2026}")
            },
        ]
    }

    /// `act` sends nothing but one refusal report and opens nothing. The test clock then moves on, because the
    /// store reports at most one refusal a second for each kind of operation.
    private func assertRefused(_ rig: OfferCardRig, _ what: String, file: StaticString = #filePath, line: UInt = #line,
                               _ act: () -> Void) {
        let framesBefore = rig.sent.frames.count
        let reviewsBefore = rig.log.reviews.count
        act()
        let added = Array(rig.sent.frames[framesBefore...])
        let reports = added.filter { frame in
            if case .refusalReport = frame { return true }
            return false
        }
        XCTAssertEqual(reports.count, 1, "\(what): the refusal is reported once, got \(added)", file: file, line: line)
        XCTAssertEqual(added.count, 1, "\(what): only a refusal report may go out, got \(added)", file: file, line: line)
        XCTAssertEqual(rig.sent.anyStartCount, 0, "\(what): a start was sent", file: file, line: line)
        XCTAssertEqual(rig.log.reviews.count, reviewsBefore, "\(what): a review was opened", file: file, line: line)
        XCTAssertTrue(rig.log.menus.isEmpty, "\(what): a menu opened", file: file, line: line)
        rig.advance(1.5)
    }

    /// Runs every operation as a person and checks what each did, by what it added. The Accessibility actions are
    /// included only with `includeAccessibility`: they work only with VoiceOver on (a rig built with `voiceOver: true`).
    private func assertAllWorkForAPerson(_ rig: OfferCardRig, _ context: String, includeAccessibility: Bool = false,
                                         file: StaticString = #filePath, line: UInt = #line,
                                         wrap: (() -> Void) -> Void = { $0() }) {
        for op in operations(rig) where includeAccessibility || !op.viaAccessibility {
            let starts = rig.sent.cardOfferStarts.count
            let reviews = rig.log.reviews.count
            wrap { op.act() }
            let name = "\(context): \(op.name)"
            if op.runsNow {
                XCTAssertEqual(rig.sent.cardOfferStarts.count, starts + 1, "\(name) sends one start", file: file, line: line)
                XCTAssertEqual(rig.sent.cardOfferStarts.last?.gesture, .cmdRun, name, file: file, line: line)
                XCTAssertEqual(rig.log.reviews.count, reviews, "\(name) opens no review", file: file, line: line)
                rig.releasePendingStart()   // the card refuses everything else while a start waits
            } else {
                XCTAssertEqual(rig.log.reviews.count, reviews + 1, "\(name) opens the review", file: file, line: line)
                XCTAssertEqual(rig.sent.cardOfferStarts.count, starts, "\(name) sends nothing", file: file, line: line)
            }
        }
        XCTAssertTrue(rig.sent.refusalReports.isEmpty, "\(context): nothing was refused", file: file, line: line)
    }

    // MARK: M2-3 A plain click does nothing

    func testM2_3_aPlainClickOnTheRunIconSendsNothingAndOpensNothing() {
        let rig = makeOfferCard()
        XCTAssertTrue(rig.card.hasRunControl, "harness")

        rig.click()

        rig.assertNothingHappened("for a plain click")
        XCTAssertEqual(rig.card.statusText, "")
    }

    func testM2_3_aClickWithTheWrongModifiersDoesNothing() {
        let wrong: [NSEvent.ModifierFlags] = [[.option], [.shift, .command], [.command, .option], [.shift, .option],
                                              [.shift, .command, .option]]
        for modifiers in wrong {
            let rig = makeOfferCard()

            rig.click(modifiers)

            rig.assertNothingHappened("for modifiers \(modifiers.rawValue)")
        }
    }

    // MARK: M2-4 Shift+click: the review

    func testM2_4_shiftClickOpensTheReviewOnceWithTheOfferedBytesAndTheirHashAndSendsNothing() {
        let rig = makeOfferCard()

        rig.shiftClick()

        XCTAssertEqual(rig.log.reviews.count, 1)
        guard let review = rig.log.reviews.first else { return }
        XCTAssertTrue(RunViews.sameBytes(review.command, Fx.command), "byte-identical to the offer")
        XCTAssertEqual(review.sha256, Fx.sha256(Fx.command), "the SHA-256 of exactly those bytes")
        XCTAssertEqual(review.offerId, Fx.offerId)
        XCTAssertEqual(review.toolUseId, Fx.toolUseId)
        XCTAssertEqual(review.agent, "cody")
        XCTAssertEqual(review.cwd, "/Users/example/Code/project")
        XCTAssertEqual(review.tag, Fx.tag)
        XCTAssertTrue(rig.sent.frames.isEmpty, "the click sends nothing to the daemon: \(rig.sent.frames)")
        XCTAssertTrue(rig.log.menus.isEmpty)
    }

    func testM2_4_theReviewOfACommandWithAHiddenCharacterCarriesTheRawBytesAndTheirHash() {
        let command = "echo a\u{202E}b"
        let rig = makeOfferCard(offers: [Fx.offer(command: command)], call: Fx.call(command: command))

        rig.shiftClick()

        XCTAssertEqual(rig.log.reviews.count, 1)
        XCTAssertTrue(RunViews.sameBytes(rig.log.reviews.first?.command ?? "", command), "not the badge text")
        XCTAssertEqual(rig.log.reviews.first?.sha256, Fx.sha256(command), "the hash is of the raw bytes")
    }

    func testM2_4_shiftClickReviewsOnlyWhenTheClickEndsOnTheIcon() {
        let rig = makeOfferCard()

        rig.down([.shift])
        rig.up([.shift], inside: false)

        rig.assertNothingHappened("for a click released away from the icon")
    }

    // MARK: M2-4 The review sheet

    private func reviewSheet(_ rig: OfferCardRig, review: CommandOfferReview) -> SheetRig {
        makeSheet(rig.runs, focusName: "Billing", cwd: review.cwd, initialText: review.command,
                  source: .offered(agent: review.agent, focus: "Billing"), offer: review, tag: review.tag)
    }

    func testM2_4_theReviewSheetHoldsExactlyTheOfferedTextNamesItsSourceAndSendsNothingUntilRun() throws {
        let rig = makeOfferCard()
        rig.shiftClick()
        let review = try XCTUnwrap(rig.log.reviews.first)

        let sheet = reviewSheet(rig, review: review)

        XCTAssertTrue(RunViews.sameBytes(sheet.sheet.editor.string, Fx.command), "the field holds exactly the offered text")
        XCTAssertEqual(sheet.sheet.sourceLineText, "Source: Offered by cody in Billing")
        XCTAssertTrue(RunViews.visibleTexts(in: sheet.window.contentView!).contains("Source: Offered by cody in Billing"))
        XCTAssertTrue(rig.sent.frames.isEmpty, "nothing is sent until Run: \(rig.sent.frames)")
    }

    func testM2_4_runningTheReviewedTextUneditedSendsTheOfferWithItsHashAndNoScript() throws {
        let rig = makeOfferCard()
        rig.shiftClick()
        let review = try XCTUnwrap(rig.log.reviews.first)
        let sheet = reviewSheet(rig, review: review)

        sheet.sheet.performRun(event: RunEvents.human(in: sheet.window))

        XCTAssertEqual(rig.sent.frames.count, 1, "one frame: \(rig.sent.frames)")
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1)
        let start = try XCTUnwrap(rig.sent.cardOfferStarts.first)
        XCTAssertEqual(start.offerId, Fx.offerId)
        XCTAssertEqual(start.sha256, Fx.sha256(Fx.command))
        XCTAssertEqual(start.gesture, .shiftReview)
        XCTAssertEqual(start.tag, Fx.tag)
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: try XCTUnwrap(rig.sent.frames[0].encoded())) as? [String: Any])
        XCTAssertNil(object["script"], "an offer goes by id and hash: no second text on the wire")
        XCTAssertEqual(object["gesture"] as? String, "shift_review")
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    func testM2_4_runningEditedTextSendsTheOperatorsOwnRunNamingTheOfferAndTheCardSaysItWasEdited() throws {
        let rig = makeOfferCard()
        rig.shiftClick()
        let review = try XCTUnwrap(rig.log.reviews.first)
        let sheet = reviewSheet(rig, review: review)
        let edited = "git status --short\n    git log -1"

        sheet.sheet.editor.typeAsPerson(edited)
        XCTAssertTrue(rig.sent.frames.isEmpty, "editing sends nothing")
        sheet.sheet.performRun(event: RunEvents.human(in: sheet.window))

        XCTAssertEqual(rig.sent.frames.count, 1, "\(rig.sent.frames)")
        XCTAssertTrue(rig.sent.cardOfferStarts.isEmpty, "an edited text is not the offer")
        let start = try XCTUnwrap(rig.sent.cardEditedStarts.first)
        XCTAssertTrue(RunViews.sameBytes(start.script, edited), "the script is the edited text byte for byte")
        XCTAssertEqual(start.editedFromOffer, Fx.offerId)
        XCTAssertEqual(start.gesture, .shiftReview)
        XCTAssertEqual(start.cwd, Fx.cwd)

        rig.runs.daemonStartsLastOfferRequest(script: edited)

        let record = rig.runs.store.record("run-1")
        XCTAssertEqual(record?.offerEdited, true)
        XCTAssertEqual(rig.card.editedText, "Edited before running")
        XCTAssertTrue(rig.visibleTexts.contains("Edited before running"), "\(rig.visibleTexts)")
        XCTAssertEqual(rig.card.resultCardViews.count, 1, "the result sits under the card that offered it")
    }

    func testM2_4_aRunOfTheUneditedOfferIsNotMarkedEdited() throws {
        let rig = makeOfferCard()
        rig.shiftClick()
        let review = try XCTUnwrap(rig.log.reviews.first)
        let sheet = reviewSheet(rig, review: review)

        sheet.sheet.performRun(event: RunEvents.human(in: sheet.window))
        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)

        XCTAssertEqual(rig.runs.store.record("run-1")?.offerEdited, false)
        XCTAssertNil(rig.card.editedText)
        XCTAssertEqual(rig.card.resultCardViews.count, 1)
    }

    // MARK: M2-5 ⌘+click: run at once

    func testM2_5_commandClickOnACommandVisibleInFullSendsExactlyOneStartFromTheOffer() throws {
        let rig = makeOfferCard()

        rig.commandClick()

        XCTAssertEqual(rig.sent.frames.count, 1, "one frame and nothing else: \(rig.sent.frames)")
        let start = try XCTUnwrap(rig.sent.cardOfferStarts.first)
        XCTAssertEqual(start.offerId, Fx.offerId)
        XCTAssertEqual(start.sha256, Fx.sha256(Fx.command), "the hash of the displayed text")
        XCTAssertEqual(start.gesture, .cmdRun)
        XCTAssertEqual(start.tag, Fx.tag)
        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: try XCTUnwrap(rig.sent.frames[0].encoded())) as? [String: Any])
        XCTAssertEqual(object["type"] as? String, "run_command_start")
        XCTAssertNil(object["script"], "no script: the daemon runs the text it stored")
        let source = try XCTUnwrap(object["source"] as? [String: Any])
        XCTAssertEqual(source["kind"] as? String, "offer")
        XCTAssertEqual(source["offer_id"] as? String, Fx.offerId)
        XCTAssertEqual(source["sha256"] as? String, Fx.sha256(Fx.command))
        XCTAssertTrue(rig.log.reviews.isEmpty, "⌘+click does not open the review")
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    func testM2_5_theDaemonStartingTheRunShowsOneResultCardUnderTheCardWithTheOfferedTextAndSource() throws {
        let rig = makeOfferCard()
        XCTAssertTrue(rig.card.resultCardViews.isEmpty, "harness")

        rig.commandClick()
        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)

        XCTAssertEqual(rig.card.resultCardViews.count, 1)
        let record = try XCTUnwrap(rig.card.resultCardViews.first?.record)
        XCTAssertTrue(RunViews.sameBytes(record.script, Fx.command), "the offered text, byte for byte")
        XCTAssertEqual(record.source.label, "Offered by cody")
        XCTAssertEqual(rig.sent.anyStartCount, 1, "the card did not start anything more")
    }

    /// A second run of an offer this app already ran is the review's Run (a ⌘+click says "already run").
    func testM2_5_eachRunIsOneRequestAndMakesItsOwnResultCard() throws {
        let rig = makeOfferCard()

        rig.commandClick()
        rig.runs.daemonStartsLastOfferRequest(runId: "run-1", script: Fx.command)
        rig.shiftClick()
        let review = try XCTUnwrap(rig.log.reviews.first)
        let sheet = reviewSheet(rig, review: review)
        sheet.sheet.performRun(event: RunEvents.human(in: sheet.window))
        rig.runs.daemonStartsLastOfferRequest(runId: "run-2", script: Fx.command)

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 2)
        XCTAssertEqual(Set(rig.sent.cardOfferStarts.map(\.clientRequestId)).count, 2, "two request ids")
        XCTAssertEqual(rig.card.resultCardViews.count, 2)
    }

    func testM2_5_aRunThatBelongsToAnotherCardDoesNotShowUnderThisOne() {
        let first = makeOfferCard(offers: [Fx.offer(), Fx.offer(id: "offer-2", toolUseId: "toolu_2")])
        let second = makeOfferCard(offers: [Fx.offer(), Fx.offer(id: "offer-2", toolUseId: "toolu_2")],
                                   call: Fx.call(toolUseId: "toolu_2"), sharing: first)

        first.commandClick()
        first.runs.daemonStartsLastOfferRequest(script: Fx.command)

        XCTAssertEqual(first.card.resultCardViews.count, 1)
        XCTAssertTrue(second.card.resultCardViews.isEmpty)
    }

    func testM2_5_theCardIsToldNothingWhenNotConnectedAndSendsNothing() {
        let rig = makeOfferCard()
        rig.runs.store.connectionChanged(false)

        rig.commandClick()

        XCTAssertEqual(rig.sent.anyStartCount, 0, "nothing is sent into a dead connection")
        XCTAssertFalse(rig.card.statusText.isEmpty, "and the card says so")
    }

    // MARK: A refusal from the daemon

    private static let offerRefusals = ["offer_changed", "offer_needs_review", "offer_too_new", "offer_not_live", "offer_wrong_gesture"]

    func testTheDaemonsRefusalOfAnOfferedStartShowsInPlainWordsOnTheCardAndIsNeverRetried() throws {
        for code in Self.offerRefusals {
            let rig = makeOfferCard()
            rig.commandClick()
            let request = try XCTUnwrap(rig.sent.cardOfferStarts.first).clientRequestId

            rig.runs.daemonRefuses(requestId: request, code: code)

            let sentence = RunCommandRefusalText.sentence(for: RunCommandRefusedWire(clientRequestId: request, code: code, detail: ""))
            XCTAssertNotEqual(sentence, "The command could not be started.", "\(code) has its own wording")
            XCTAssertEqual(rig.card.statusText, sentence, code)
            XCTAssertTrue(rig.visibleTexts.contains(sentence), "\(code): on screen: \(rig.visibleTexts)")
            XCTAssertEqual(rig.sent.anyStartCount, 1, "\(code): the card never sends the start again")
            XCTAssertTrue(rig.card.resultCardViews.isEmpty, "\(code): nothing ran, so no result card")
        }
    }

    func testARefusalForAnotherRequestOrAnotherCardChangesNothing() throws {
        let first = makeOfferCard(offers: [Fx.offer(), Fx.offer(id: "offer-2", toolUseId: "toolu_2")])
        let second = makeOfferCard(offers: [Fx.offer(), Fx.offer(id: "offer-2", toolUseId: "toolu_2")],
                                   call: Fx.call(toolUseId: "toolu_2"), sharing: first)
        first.commandClick()
        let request = try XCTUnwrap(first.sent.cardOfferStarts.first).clientRequestId

        first.runs.daemonRefuses(requestId: "someone-elses-request", code: "offer_changed")
        XCTAssertEqual(first.card.statusText, "", "a refusal for another request id")

        first.runs.daemonRefuses(requestId: request, code: "offer_changed")
        XCTAssertFalse(first.card.statusText.isEmpty, "the card that asked shows it")
        XCTAssertEqual(second.card.statusText, "", "another card does not")
        XCTAssertFalse(second.visibleTexts.contains(first.card.statusText))
        XCTAssertEqual(first.sent.anyStartCount, 1)
    }

    func testAfterARefusalAFreshGestureIsAFreshRequestAndClearsTheReason() throws {
        let rig = makeOfferCard()
        rig.commandClick()
        let first = try XCTUnwrap(rig.sent.cardOfferStarts.first).clientRequestId
        rig.runs.daemonRefuses(requestId: first, code: "offer_too_new")
        XCTAssertFalse(rig.card.statusText.isEmpty, "harness")

        rig.commandClick()

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 2)
        XCTAssertNotEqual(rig.sent.cardOfferStarts.last?.clientRequestId, first, "a new gesture is a new request")
        XCTAssertEqual(rig.card.statusText, "")
    }

    func testOneGestureIsOneRequestAndTheCardNeverResendsOnItsOwn() throws {
        let rig = makeOfferCard()
        rig.commandClick()
        let request = try XCTUnwrap(rig.sent.cardOfferStarts.first).clientRequestId

        // Everything that can happen to a start in flight: a lost connection, a snapshot, a refresh, a re-sent list.
        rig.runs.store.connectionChanged(false)
        rig.runs.store.connectionChanged(true)
        rig.runs.store.ingest(.snapshotBegin(runs: 0))
        rig.runs.store.ingest(.snapshotEnd(delivered: 0, failed: 0))
        rig.card.refresh()
        rig.ingest([Fx.offer()])
        rig.advance(60)
        rig.card.refresh()
        rig.runs.daemonRefuses(requestId: request, code: "offer_changed")
        rig.card.refresh()

        XCTAssertEqual(rig.sent.anyStartCount, 1, "frames: \(rig.sent.frames)")
    }

    // MARK: M2-7 Only a person's gesture acts

    func testM2_7_everyGestureWorksForAPersonsEvent() {
        let rig = makeOfferCard()

        assertAllWorkForAPerson(rig, "a person")
    }

    func testM2_7_everyGestureIsRefusedAndReportedWhileAppControlDrivesTheApp() {
        let rig = makeOfferCard()

        for op in operations(rig) {
            assertRefused(rig, op.name) { rig.asAppControl { op.act() } }
        }
    }

    func testM2_7_everyGestureIsRefusedAndReportedForAStaleEvent() {
        let rig = makeOfferCard()

        for op in operations(rig, age: 10) {
            assertRefused(rig, "stale \(op.name)") { op.act() }
        }
    }

    func testM2_7_everyGestureIsRefusedAndReportedForAnEventStampedInTheFuture() {
        let rig = makeOfferCard()

        for op in operations(rig, age: -5) {
            assertRefused(rig, "future-stamped \(op.name)") { op.act() }
        }
    }

    func testM2_7_aKeyThatAppControlStampedIsRefusedAndReported() {
        let rig = makeOfferCard()
        let keys: [(String, UInt16, String, NSEvent.ModifierFlags)] = [
            ("\u{2303}Return", 36, "\r", [.control]), ("Return", 36, "\r", []), ("Space", 49, " ", []),
        ]

        for (name, code, characters, modifiers) in keys {
            let event = rig.key(code, characters, modifiers, appControl: true)
            XCTAssertTrue(SyntheticInputGate.isSynthetic(event), "harness: \(name) is stamped")
            assertRefused(rig, "stamped \(name)") { rig.card.keyDown(with: event) }
        }
    }

    func testM2_7_anAccessibilityPressWithVoiceOverOffAndNoEventIsRefusedAndReported() throws {
        let rig = makeOfferCard(voiceOver: false)
        let snapshot = try XCTUnwrap(rig.card.currentSnapshot())

        assertRefused(rig, "review with no event") { XCTAssertFalse(rig.card.performReview(snapshot, event: nil)) }
        assertRefused(rig, "menu review with no event") {
            XCTAssertFalse(rig.card.performReview(snapshot, event: nil, fromMenu: true))
        }
    }

    func testM2_7_withVoiceOverOnAnActionWithNoEventWorks() throws {
        let rig = makeOfferCard(voiceOver: true)
        let snapshot = try XCTUnwrap(rig.card.currentSnapshot())

        XCTAssertTrue(rig.card.performReview(snapshot, event: nil))
        XCTAssertEqual(rig.log.reviews.count, 1)
        XCTAssertEqual(rig.sent.anyStartCount, 0, "no event: nothing runs (performRunNow takes a non-optional NSEvent: a compile-time guarantee)")
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    func testM2_7_withVoiceOverOnTheAccessibilityActionsWorkForAPersonsEvent() {
        let rig = makeOfferCard(voiceOver: true)

        assertAllWorkForAPerson(rig, "VoiceOver on", includeAccessibility: true)
    }

    func testM2_7_withVoiceOverOffTheAccessibilityActionsAreRefusedAndReportedEvenAfterAPersonsClick() {
        let rig = makeOfferCard(voiceOver: false)

        for op in operations(rig) where op.viaAccessibility {
            // Each operation first makes a fresh click of a person's the app's current event.
            assertRefused(rig, "\(op.name) with VoiceOver off") { op.act() }
        }
        XCTAssertEqual(rig.sent.refusalReports, [.run])
    }

    func testM2_7_withVoiceOverOnTheAccessibilityActionsAreRefusedAndReportedWhileAppControlDrivesTheApp() {
        let rig = makeOfferCard(voiceOver: true)

        for op in operations(rig) where op.viaAccessibility {
            assertRefused(rig, "\(op.name) while app-control runs a request") { rig.asAppControl { op.act() } }
        }
        XCTAssertEqual(rig.sent.refusalReports, [.run])
    }

    func testM2_7_theQAInstanceLetsSyntheticInputThrough() {
        let rig = makeOfferCard(allowsSynthetic: true)

        assertAllWorkForAPerson(rig, "QA instance", wrap: { rig.asAppControl($0) })
    }

    func testM2_7_theQAInstanceLetsAStampedKeyThrough() {
        let rig = makeOfferCard(allowsSynthetic: true)

        // The review first: a run waits for the daemon's answer, and nothing else begins meanwhile.
        rig.card.keyDown(with: rig.key(36, "\r", appControl: true))
        rig.card.keyDown(with: rig.key(36, "\r", [.control], appControl: true))

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1)
        XCTAssertEqual(rig.log.reviews.count, 1)
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    func testM2_7_aRefusedGestureDoesNotStopAPersonsNextOne() {
        let rig = makeOfferCard()
        assertRefused(rig, "synthetic ⌘+click") { rig.asAppControl { rig.commandClick() } }

        rig.commandClick()

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1)
    }

    func testM2_7_aRefusedMenuChoiceIsReportedAsAMenuAndTheOthersAsARun() {
        let rig = makeOfferCard()

        rig.asAppControl { rig.commandClick() }
        XCTAssertEqual(rig.sent.refusalReports, [.run])

        rig.advance(1.5)
        rig.asAppControl { chooseMenuItem(rig, titled: "Review and Run\u{2026}") }
        XCTAssertEqual(rig.sent.refusalReports, [.run, .menu])
    }

    /// An event app-control stamped at mouse-down must not start a gesture, whatever mouse-up follows it.
    func testM2_7_aMouseDownThatAppControlStampedStartsNoGesture() throws {
        for (modifiers, cg) in [(NSEvent.ModifierFlags.command, CGEventFlags.maskCommand),
                                (NSEvent.ModifierFlags.shift, CGEventFlags.maskShift)] {
            let rig = makeOfferCard()
            let raw = rig.mouse(.leftMouseDown, modifiers)
            let cgEvent = try XCTUnwrap(raw.cgEvent)
            cgEvent.flags = cg
            cgEvent.setIntegerValueField(.mouseEventClickState, value: 1)
            cgEvent.setIntegerValueField(.eventSourceUserData, value: SyntheticInputGate.marker)
            let stamped = try XCTUnwrap(NSEvent(cgEvent: cgEvent))
            XCTAssertTrue(SyntheticInputGate.isSynthetic(stamped), "harness: stamped")
            XCTAssertTrue(stamped.modifierFlags.contains(modifiers), "harness: the stamp kept the modifier")
            XCTAssertEqual(stamped.clickCount, 1, "harness: the stamp kept the click count")

            rig.icon.mouseDown(with: stamped)
            rig.up(modifiers)

            XCTAssertEqual(rig.sent.anyStartCount, 0, "a stamped mouse-down started a run (\(modifiers.rawValue))")
            XCTAssertTrue(rig.log.reviews.isEmpty, "a stamped mouse-down opened a review (\(modifiers.rawValue))")
        }
    }

    // MARK: M2-8 Timing, double-clicks, what was under the pointer

    func testM2_8_aGestureInTheFirstSecondTheCardIsOnScreenDoesNothingAndWorksAtOneSecond() {
        let rig = makeOfferCard(voiceOver: true, settle: false)

        rig.setClock(secondsAfterAppearance: 0.99)
        for op in operations(rig) { op.act() }
        rig.assertNothingHappened("0.99 s after the card appeared")

        rig.setClock(secondsAfterAppearance: 1.0)
        assertAllWorkForAPerson(rig, "at 1.0 s", includeAccessibility: true)
    }

    func testM2_8_aGestureRightAfterOffersWereSwitchedBackOnIsRefusedForASecond() {
        let rig = makeOfferCard(voiceOver: true)
        rig.offers.setEnabled(false)
        rig.offers.setEnabled(true)
        let switchedOn = rig.clock.date
        XCTAssertTrue(rig.card.hasRunControl, "harness: the icon is back")

        for op in operations(rig) { op.act() }
        rig.clock.date = switchedOn.addingTimeInterval(0.99)
        for op in operations(rig) { op.act() }
        rig.assertNothingHappened("within a second of switching offers back on")

        rig.clock.date = switchedOn.addingTimeInterval(1.0)
        assertAllWorkForAPerson(rig, "a second after switching on", includeAccessibility: true)
    }

    func testM2_8_aGestureRightAfterTheAppReconnectedIsRefusedForASecond() {
        let rig = makeOfferCard(voiceOver: true)
        rig.offers.connectionChanged(false)
        rig.offers.connectionChanged(true)
        rig.ingest([Fx.offer()])
        let reconnected = rig.clock.date
        XCTAssertTrue(rig.card.hasRunControl, "harness: the daemon sent the offer again")

        for op in operations(rig) { op.act() }
        rig.clock.date = reconnected.addingTimeInterval(0.99)
        for op in operations(rig) { op.act() }
        rig.assertNothingHappened("within a second of reconnecting")

        rig.clock.date = reconnected.addingTimeInterval(1.0)
        assertAllWorkForAPerson(rig, "a second after reconnecting", includeAccessibility: true)
    }

    func testM2_8_aRunControlThatAppearsOnACardAlreadyOnScreenHasItsOwnFirstSecond() {
        for (name, modifiers) in [("\u{2318}+click", NSEvent.ModifierFlags.command), ("Shift+click", .shift)] {
            // On screen for 10 s with no record of the offer: a copy-only card.
            let rig = makeOfferCard(offers: nil, voiceOver: true, settle: false)
            rig.setClock(secondsAfterAppearance: 10)
            rig.card.refresh()
            XCTAssertFalse(rig.card.hasRunControl, "harness: no record, no run control")

            rig.ingest([Fx.offer()])
            let arrived = rig.clock.date
            XCTAssertTrue(rig.card.hasRunControl, "harness: the live offer arrived")

            rig.click(modifiers)
            rig.clock.date = arrived.addingTimeInterval(0.99)
            rig.click(modifiers)
            rig.assertNothingHappened("for \(name) within a second of the run control appearing")

            rig.clock.date = arrived.addingTimeInterval(1.0)
            rig.click(modifiers)
            if modifiers == .command {
                XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "\(name) at +1.0 s runs")
            } else {
                XCTAssertEqual(rig.log.reviews.count, 1, "\(name) at +1.0 s opens the review")
                XCTAssertEqual(rig.sent.anyStartCount, 0)
            }
        }
    }

    func testM2_8_aKeyOrAccessibilityActionRightAfterTheRunControlAppearsDoesNothingEither() {
        let rig = makeOfferCard(offers: nil, voiceOver: true, settle: false)
        rig.setClock(secondsAfterAppearance: 10)
        rig.card.refresh()
        rig.ingest([Fx.offer()])
        let arrived = rig.clock.date

        rig.clock.date = arrived.addingTimeInterval(0.99)
        for op in operations(rig) { op.act() }
        rig.assertNothingHappened("for any gesture within a second of the run control appearing")

        rig.clock.date = arrived.addingTimeInterval(1.0)
        assertAllWorkForAPerson(rig, "a second after the run control appeared", includeAccessibility: true)
    }

    func testM2_8_theSecondClickOfADoubleClickIsNoGesture() {
        let rig = makeOfferCard()

        rig.click([.command], clickCount: 2)
        rig.click([.shift], clickCount: 2)
        rig.click([.command], clickCount: 3)

        rig.assertNothingHappened("for the second click of a double-click")
    }

    func testM2_8_commandDoubleClickSendsExactlyOneStartInTotal() {
        let rig = makeOfferCard()

        rig.click([.command], clickCount: 1)
        rig.click([.command], clickCount: 2)

        XCTAssertEqual(rig.sent.anyStartCount, 1)
    }

    func testM2_8_shiftDoubleClickOpensTheReviewOnce() {
        let rig = makeOfferCard()

        rig.click([.shift], clickCount: 1)
        rig.click([.shift], clickCount: 2)

        XCTAssertEqual(rig.log.reviews.count, 1)
    }

    func testM2_8_twoSeparateCommandClicksAfterTheFirstWasRefusedAreTwoRequests() {
        let rig = makeOfferCard()

        rig.commandClick()
        rig.releasePendingStart()
        rig.commandClick()

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 2)
    }

    /// What a ⌘+click judged at mouse-down is what runs, so a text that changed before mouse-up runs nothing (the
    /// card says why: `CommandOfferFeedbackTests` pins the words); the next gesture acts on what is shown now.
    func testM2_8_aCommandClickWhoseOfferWasReplacedBeforeMouseUpSendsNothingAndTheNextOneActsOnTheNewText() {
        let rig = makeOfferCard()
        let newCommand = "make deploy"

        rig.down([.command])
        rig.ingest([Fx.offer(command: newCommand, id: "offer-new")])
        XCTAssertEqual(rig.card.commandText, newCommand, "harness: the card now shows the new offer")
        rig.up([.command])

        XCTAssertEqual(rig.sent.anyStartCount, 0, "the text under the pointer is no longer the text shown: nothing runs")
        XCTAssertEqual(rig.card.statusLine, .refusal(.changedSinceShown))

        rig.commandClick()
        XCTAssertEqual(rig.sent.cardOfferStarts.last?.offerId, "offer-new", "the next gesture acts on what is shown now")
        XCTAssertEqual(rig.sent.cardOfferStarts.last?.sha256, Fx.sha256(newCommand))
    }

    func testM2_8_aShiftClickReviewsTheTextUnderThePointerAtMouseDownEvenIfTheOfferIsReplacedBeforeMouseUp() {
        let rig = makeOfferCard()

        rig.down([.shift])
        rig.ingest([Fx.offer(command: "make deploy", id: "offer-new")])
        rig.up([.shift])

        XCTAssertEqual(rig.log.reviews.count, 1)
        XCTAssertEqual(rig.log.reviews.first?.offerId, Fx.offerId)
        XCTAssertTrue(RunViews.sameBytes(rig.log.reviews.first?.command ?? "", Fx.command))
        XCTAssertEqual(rig.log.reviews.first?.sha256, Fx.sha256(Fx.command))
    }

    func testM2_8_aMouseUpOutsideTheIconSendsNothingAndNothingStaysPending() {
        let rig = makeOfferCard()

        rig.down([.command])
        rig.up([.command], inside: false)
        rig.assertNothingHappened("for a click released away from the icon")

        rig.up([.command])
        rig.assertNothingHappened("for a later mouse-up with no mouse-down of its own")
    }

    func testM2_8_aMouseUpWithNoMouseDownDoesNothing() {
        let rig = makeOfferCard()

        rig.up([.command])
        rig.up([.shift])

        rig.assertNothingHappened("for a mouse-up alone")
    }

    func testM2_8_aMouseDownThatBecameAPlainClickRunsNothing() {
        let rig = makeOfferCard()

        rig.down([.command])
        rig.down([])        // another press with no modifier: the earlier one is dropped
        rig.up([.command])

        rig.assertNothingHappened("when the gesture was replaced by a plain click")
    }

    // MARK: M2-8 The first second follows the run icon, and a press must begin after it

    /// ⌘+click and Shift+click, as a person's, do nothing at all.
    private func assertBothClicksDoNothing(_ rig: OfferCardRig, _ when: String, file: StaticString = #filePath,
                                           line: UInt = #line) {
        rig.commandClick()
        rig.shiftClick()
        rig.assertNothingHappened(when, file: file, line: line)
    }

    /// ⌘+click sends one start and Shift+click opens one review, each in addition to what had happened.
    private func assertBothClicksWork(_ rig: OfferCardRig, _ when: String, file: StaticString = #filePath,
                                      line: UInt = #line) {
        let starts = rig.sent.cardOfferStarts.count
        let reviews = rig.log.reviews.count
        rig.shiftClick()   // first: a run makes the card refuse everything else while its start waits
        XCTAssertEqual(rig.log.reviews.count, reviews + 1, "Shift+click \(when) opens the review", file: file, line: line)
        XCTAssertEqual(rig.sent.cardOfferStarts.count, starts, "Shift+click \(when) sends nothing", file: file, line: line)
        rig.commandClick()
        XCTAssertEqual(rig.sent.cardOfferStarts.count, starts + 1, "\u{2318}+click \(when) runs", file: file, line: line)
        XCTAssertEqual(rig.log.reviews.count, reviews + 1, "\u{2318}+click \(when) opens no review", file: file, line: line)
    }

    func testM2_8_aCardThatMovesUnderAStationaryPointerHasItsFirstSecondAgain() {
        let rig = makeOfferCard()
        rig.commandClick()
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "harness: a settled card runs at 1.0 s")
        rig.releasePendingStart()
        rig.sent.frames.removeAll()

        let iconBefore = rig.iconFrameInWindow
        let moved = rig.clock.date
        rig.moveCard(by: 40)
        XCTAssertNotEqual(rig.iconFrameInWindow.minY, iconBefore.minY, "harness: the run icon moved")

        rig.clock.date = moved.addingTimeInterval(0.5)
        assertBothClicksDoNothing(rig, "0.5 s after the card moved")
        rig.clock.date = moved.addingTimeInterval(0.99)
        assertBothClicksDoNothing(rig, "0.99 s after the card moved")

        rig.clock.date = moved.addingTimeInterval(1.0)
        assertBothClicksWork(rig, "1.0 s after the card moved")
        XCTAssertTrue(rig.sent.refusalReports.isEmpty, "waiting out the guard is not a refusal")
    }

    func testM2_8_aCardThatMovesSidewaysHasItsFirstSecondAgainToo() throws {
        let rig = makeOfferCard()
        let leading = try XCTUnwrap(rig.card.superview?.constraints.first {
            ($0.firstItem as? NSView) === rig.card && $0.firstAttribute == .leading
        })
        let moved = rig.clock.date

        leading.constant += 30
        rig.relayout()

        rig.clock.date = moved.addingTimeInterval(0.5)
        assertBothClicksDoNothing(rig, "0.5 s after the card moved sideways")
        rig.clock.date = moved.addingTimeInterval(1.0)
        assertBothClicksWork(rig, "1.0 s after the card moved sideways")
    }

    func testM2_8_aKeyOrAccessibilityActionRightAfterTheCardMovedDoesNothingEither() {
        let rig = makeOfferCard(voiceOver: true)
        let moved = rig.clock.date
        rig.moveCard(by: 40)

        rig.clock.date = moved.addingTimeInterval(0.99)
        for op in operations(rig) { op.act() }
        rig.assertNothingHappened("for any gesture within a second of the card moving")

        rig.clock.date = moved.addingTimeInterval(1.0)
        assertAllWorkForAPerson(rig, "a second after the card moved", includeAccessibility: true)
    }

    func testM2_8_aCardTakenOutOfTheWindowAndPutBackHasItsFirstSecondAgain() {
        let rig = makeOfferCard()
        let content = rig.window.contentView!

        rig.card.removeFromSuperview()
        rig.advance(120)
        rig.putCardBack(into: content)
        let putBack = rig.clock.date

        assertBothClicksDoNothing(rig, "when the card was just put back")
        rig.clock.date = putBack.addingTimeInterval(0.5)
        assertBothClicksDoNothing(rig, "0.5 s after the card was put back")

        rig.clock.date = putBack.addingTimeInterval(1.0)
        assertBothClicksWork(rig, "1.0 s after the card was put back")
    }

    func testM2_8_aCardScrolledUnderAStationaryPointerHasItsFirstSecondAgain() {
        let rig = makeOfferCard(scroll: OfferCardScroll(viewport: 400, documentHeight: 2000, cardTop: 100))
        rig.commandClick()
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "harness: a settled card in a scroll view runs")
        rig.releasePendingStart()
        rig.sent.frames.removeAll()

        let iconBefore = rig.iconFrameInWindow
        let scrolled = rig.clock.date
        rig.scroll(to: 30)
        XCTAssertNotEqual(rig.iconFrameInWindow.minY, iconBefore.minY, "harness: scrolling moved the run icon")

        rig.clock.date = scrolled.addingTimeInterval(0.5)
        assertBothClicksDoNothing(rig, "0.5 s after the scroll")
        rig.clock.date = scrolled.addingTimeInterval(0.99)
        assertBothClicksDoNothing(rig, "0.99 s after the scroll")

        rig.clock.date = scrolled.addingTimeInterval(1.0)
        assertBothClicksWork(rig, "1.0 s after the scroll")
    }

    /// A move nobody was told about (no layout, no scroll, no notification) still costs the click that follows it.
    func testM2_8_aMoveNoNotificationReachedStillRefusesTheNextClickAndGestures() throws {
        let rig = makeOfferCard(voiceOver: true, scroll: OfferCardScroll(viewport: 400, documentHeight: 2000, cardTop: 100))
        let iconBefore = rig.iconFrameInWindow
        XCTAssertEqual(rig.guardRestartCauses, [.cameIntoView], "harness: the guard has restarted only for the card's appearance")

        // Scroll the transcript with every notification the card listens to switched off, and without letting the
        // run loop turn (no layout, no deferred sample): nothing tells the card.
        var ancestor = rig.card.superview
        while let view = ancestor {
            view.postsFrameChangedNotifications = false
            (view as? NSClipView)?.postsBoundsChangedNotifications = false
            ancestor = view.superview
        }
        let clip = try XCTUnwrap(rig.scrollView).contentView
        clip.scroll(to: NSPoint(x: 0, y: 25))
        XCTAssertNotEqual(rig.iconFrameInWindow.minY, iconBefore.minY, "harness: the run icon moved")
        let moved = rig.clock.date

        for op in operations(rig) { op.act() }
        rig.assertNothingHappened("for the first gesture after an unobserved move")
        XCTAssertEqual(rig.guardRestartCauses, [.cameIntoView, .moved], "the gesture noticed the move and restarted the guard")
        rig.clock.date = moved.addingTimeInterval(0.99)
        for op in operations(rig) { op.act() }
        rig.assertNothingHappened("0.99 s after an unobserved move")

        rig.clock.date = moved.addingTimeInterval(1.0)
        assertAllWorkForAPerson(rig, "1.0 s after an unobserved move", includeAccessibility: true)
    }

    func testM2_8_aCardBuiltOutOfSightInAScrollViewHasItsFirstSecondWhenItScrollsIntoView() {
        let rig = makeOfferCard(settle: false,
                                scroll: OfferCardScroll(viewport: 300, documentHeight: 3000, cardTop: 1500))
        XCTAssertTrue(rig.card.hasRunControl, "harness: the offer is live")
        rig.advance(10)

        assertBothClicksDoNothing(rig, "on a card 10 s old that nobody has seen")

        rig.scroll(to: 1400)
        let seen = rig.clock.date
        assertBothClicksDoNothing(rig, "the moment the card scrolled into view")
        rig.clock.date = seen.addingTimeInterval(0.5)
        assertBothClicksDoNothing(rig, "0.5 s after the card scrolled into view")
        rig.clock.date = seen.addingTimeInterval(0.99)
        assertBothClicksDoNothing(rig, "0.99 s after the card scrolled into view")

        rig.clock.date = seen.addingTimeInterval(1.0)
        assertBothClicksWork(rig, "1.0 s after the card scrolled into view")
    }

    func testM2_8_aCardScrolledOutOfSightAndBackHasItsFirstSecondAgain() {
        let rig = makeOfferCard(scroll: OfferCardScroll(viewport: 300, documentHeight: 3000, cardTop: 200))
        rig.commandClick()
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "harness: the card in view runs")
        rig.releasePendingStart()
        rig.sent.frames.removeAll()

        rig.scroll(to: 1500)
        rig.advance(30)
        assertBothClicksDoNothing(rig, "while the card is out of sight")

        rig.scroll(to: 0)
        let back = rig.clock.date
        assertBothClicksDoNothing(rig, "the moment the card is back")
        rig.clock.date = back.addingTimeInterval(1.0)
        assertBothClicksWork(rig, "1.0 s after the card is back")
    }

    func testM2_8_aCardThatSitsStillOnScreenKeepsRunningThroughLayoutsAndAScrollThatLeavesItWhereItIs() {
        let rig = makeOfferCard(voiceOver: true,
                                scroll: OfferCardScroll(viewport: 400, documentHeight: 1000, cardTop: 100))
        rig.advance(30)

        for _ in 0..<3 { rig.relayout() }
        rig.setWidth(520)
        rig.scroll(to: rig.scrollOffset)
        rig.card.refresh()
        rig.relayout()

        XCTAssertEqual(rig.guardRestartCauses, [.cameIntoView],
                       "a card that sat still never restarted its guard (a restart here names its cause)")
        assertAllWorkForAPerson(rig, "after layouts and a scroll that moved nothing", includeAccessibility: true)
    }

    func testM2_8_aCardThatGrowsBelowItsRunIconDoesNotStartTheFirstSecondAgain() {
        let rig = makeOfferCard()
        rig.commandClick()
        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
        rig.relayout()
        XCTAssertEqual(rig.card.resultCardViews.count, 1, "harness: a result card grew the card")

        rig.commandClick()

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "nothing more was sent: this offer already ran")
        XCTAssertNotEqual(rig.card.statusLine, .refusal(.guardNotPassed),
                          "the run icon did not move, so the next click is not held by the guard (it says the offer already ran)")
    }

    // A press that begins in the guard never runs, whenever it is released.

    func testM2_8_aPressBegunInsideTheFirstSecondDoesNothingEvenWhenReleasedAfterIt() {
        for (name, modifiers) in [("\u{2318}+click", NSEvent.ModifierFlags.command), ("Shift+click", .shift)] {
            let rig = makeOfferCard(settle: false)
            rig.setClock(secondsAfterAppearance: 0.3)

            rig.down(modifiers)
            rig.setClock(secondsAfterAppearance: 1.05)
            rig.up(modifiers)

            rig.assertNothingHappened("for a \(name) pressed at 0.3 s and released at 1.05 s")
            XCTAssertTrue(rig.sent.refusalReports.isEmpty, name)
        }
    }

    func testM2_8_aPressBegunAfterTheGuardAndReleasedLaterStillWorks() {
        for (name, modifiers) in [("\u{2318}+click", NSEvent.ModifierFlags.command), ("Shift+click", .shift)] {
            let rig = makeOfferCard(settle: false)
            rig.setClock(secondsAfterAppearance: 1.0)

            rig.down(modifiers)
            rig.setClock(secondsAfterAppearance: 3.0)
            rig.up(modifiers)

            if modifiers == .command {
                XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "\(name) pressed at 1.0 s and released at 3.0 s runs")
            } else {
                XCTAssertEqual(rig.log.reviews.count, 1, "\(name) pressed at 1.0 s and released at 3.0 s reviews")
                XCTAssertEqual(rig.sent.anyStartCount, 0)
            }
        }
    }

    func testM2_8_aCardThatMovesBetweenMouseDownAndMouseUpDoesNothing() {
        for (name, modifiers) in [("\u{2318}+click", NSEvent.ModifierFlags.command), ("Shift+click", .shift)] {
            let rig = makeOfferCard()

            rig.down(modifiers)
            rig.moveCard(by: 40)
            rig.up(modifiers)

            rig.assertNothingHappened("for a \(name) whose card moved before the release")
        }
    }

    // MARK: M2-9 Control+click: the menu

    private let menuTitles = ["Copy", "Review and Run\u{2026}"]

    func testM2_9_controlClickPopsUpAMenuOfCopyAndReviewAndRunAndNothingElseAndDoesNothingByItself() {
        let rig = makeOfferCard()

        rig.down([.control])
        rig.up([.control])

        XCTAssertEqual(rig.log.menus.count, 1)
        XCTAssertEqual(rig.log.menus.first?.menu.items.map(\.title), menuTitles)
        XCTAssertTrue(rig.log.menus.first?.view === rig.icon, "the menu belongs to the icon")
        XCTAssertTrue(rig.sent.frames.isEmpty, "the menu sends nothing: \(rig.sent.frames)")
        XCTAssertTrue(rig.log.reviews.isEmpty, "and opens nothing")
        XCTAssertTrue(rig.log.copies.isEmpty)
    }

    func testM2_9_controlClickWithAnotherModifierIsStillOnlyTheMenu() {
        for modifiers: NSEvent.ModifierFlags in [[.control, .command], [.control, .shift], [.control, .command, .shift]] {
            let rig = makeOfferCard()

            rig.down(modifiers)
            rig.up(modifiers)

            XCTAssertEqual(rig.log.menus.count, 1, "\(modifiers.rawValue)")
            XCTAssertEqual(rig.sent.anyStartCount, 0, "Control+\u{2318}+click must not run: \(modifiers.rawValue)")
            XCTAssertTrue(rig.log.reviews.isEmpty, "\(modifiers.rawValue)")
        }
    }

    func testM2_9_aRightClickAndTheCardsOwnContextMenuGiveTheSameMenu() throws {
        let rig = makeOfferCard()
        let event = rig.mouse(.rightMouseDown)

        let fromIcon = try XCTUnwrap(rig.icon.menu(for: event))
        let fromCard = try XCTUnwrap(rig.card.menu(for: event))

        XCTAssertEqual(fromIcon.items.map(\.title), menuTitles)
        XCTAssertEqual(fromCard.items.map(\.title), menuTitles)
        XCTAssertTrue(rig.sent.frames.isEmpty)
    }

    func testM2_9_noItemOfTheMenuRunsAnything() throws {
        let rig = makeOfferCard()
        let menu = try XCTUnwrap(rig.card.makeMenu())

        XCTAssertFalse(menu.items.contains { $0.title.localizedCaseInsensitiveContains("run now") }, "no Run now")
        XCTAssertEqual(menu.items.count, 2)

        // Choosing each item, as a person (the click that chose it is the current event).
        for item in menu.items {
            makeCurrent(rig.mouse(.leftMouseUp))
            guard let action = item.action else { return XCTFail("\(item.title) has no action") }
            _ = NSApp.sendAction(action, to: item.target, from: item)
        }

        XCTAssertEqual(rig.sent.anyStartCount, 0, "nothing in the menu path sends run_command_start: \(rig.sent.frames)")
    }

    func testM2_9_copyInTheMenuCopiesTheExactCommand() {
        let rig = makeOfferCard()

        chooseMenuItem(rig, titled: "Copy")

        XCTAssertEqual(rig.log.copies.count, 1)
        XCTAssertTrue(RunViews.sameBytes(rig.log.copies.first ?? "", Fx.command))
        XCTAssertTrue(rig.sent.frames.isEmpty)
    }

    func testM2_9_reviewAndRunInTheMenuOpensTheReviewForAPersonAndStartsNothing() {
        let rig = makeOfferCard()
        makeCurrent(rig.mouse(.leftMouseUp))

        chooseMenuItem(rig, titled: "Review and Run\u{2026}")

        XCTAssertEqual(rig.log.reviews.count, 1)
        XCTAssertTrue(RunViews.sameBytes(rig.log.reviews.first?.command ?? "", Fx.command))
        XCTAssertTrue(rig.sent.frames.isEmpty, "choosing Review and Run… starts nothing: \(rig.sent.frames)")
    }

    func testM2_9_reviewAndRunIsDisabledWhenThereIsNothingToRunAndCopyAlwaysWorks() throws {
        let rigs: [(String, OfferCardRig)] = [
            ("expired", makeOfferCard(offers: [Fx.offer(state: .expired)])),
            ("replaced", makeOfferCard(offers: [Fx.offer(state: .replaced)])),
            ("not runnable here", makeOfferCard(offers: [Fx.offer(state: .notRunnableHere)])),
            ("no record", makeOfferCard(offers: nil)),
        ]
        for (name, rig) in rigs {
            let menu = try XCTUnwrap(rig.card.makeMenu(), name)
            XCTAssertEqual(menu.items.map(\.title), menuTitles, name)
            XCTAssertTrue(menu.items[0].isEnabled, "\(name): Copy is enabled")
            XCTAssertFalse(menu.items[1].isEnabled, "\(name): Review and Run… is disabled")
        }

        let off = makeOfferCard()
        off.offers.setEnabled(false)
        XCTAssertFalse(try XCTUnwrap(off.card.makeMenu()).items[1].isEnabled, "switch off")

        let live = makeOfferCard()
        let items = try XCTUnwrap(live.card.makeMenu()).items
        XCTAssertTrue(items[0].isEnabled)
        XCTAssertTrue(items[1].isEnabled, "a live offer can be reviewed")
    }

    // MARK: M2-9 Choosing Review and Run… from the menu: the right button's release and the keyboard count

    private func contextMenuEvent(_ rig: OfferCardRig, _ type: NSEvent.EventType, windowNumber: Int? = nil,
                                  age: TimeInterval = 0) -> NSEvent {
        let number = windowNumber ?? rig.window.windowNumber
        let timestamp = rig.clock.uptime - age
        if type == .keyDown {
            return NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: timestamp,
                                    windowNumber: number, context: nil, characters: "\r",
                                    charactersIgnoringModifiers: "\r", isARepeat: false, keyCode: 36)!
        }
        return NSEvent.mouseEvent(with: type, location: .zero, modifierFlags: [], timestamp: timestamp,
                                  windowNumber: number, context: nil, eventNumber: 4243, clickCount: 1,
                                  pressure: type == .rightMouseUp ? 0 : 1)!
    }

    func testM2_9_reviewAndRunChosenByTheRightButtonsReleaseOrTheKeyboardOpensTheReviewAndReportsNothing() {
        let cases: [(String, (OfferCardRig) -> NSEvent)] = [
            ("right button released over the item, no window", { self.contextMenuEvent($0, .rightMouseUp, windowNumber: 0) }),
            ("right button released, in the card's window", { self.contextMenuEvent($0, .rightMouseUp) }),
            ("Return in the menu, no window", { self.contextMenuEvent($0, .keyDown, windowNumber: 0) }),
            ("Return, in the card's window", { self.contextMenuEvent($0, .keyDown) }),
            ("left button released", { self.contextMenuEvent($0, .leftMouseUp, windowNumber: 0) }),
        ]
        for (name, makeEvent) in cases {
            let rig = makeOfferCard()
            makeCurrent(makeEvent(rig))

            chooseMenuItem(rig, titled: "Review and Run\u{2026}")

            XCTAssertEqual(rig.log.reviews.count, 1, "\(name): opens the review")
            XCTAssertTrue(RunViews.sameBytes(rig.log.reviews.first?.command ?? "", Fx.command), name)
            XCTAssertTrue(rig.sent.frames.isEmpty, "\(name): sends nothing, not even a refusal report: \(rig.sent.frames)")
        }
    }

    func testM2_9_aMenuChoiceMadeByAStaleOrASyntheticEventIsStillRefusedAndReported() {
        let rig = makeOfferCard()

        assertRefused(rig, "stale right-button release") {
            makeCurrent(contextMenuEvent(rig, .rightMouseUp, windowNumber: 0, age: 10))
            chooseMenuItem(rig, titled: "Review and Run\u{2026}")
        }
        assertRefused(rig, "stale Return") {
            makeCurrent(contextMenuEvent(rig, .keyDown, windowNumber: 0, age: 10))
            chooseMenuItem(rig, titled: "Review and Run\u{2026}")
        }
        assertRefused(rig, "right-button release while app-control runs a request") {
            rig.asAppControl {
                makeCurrent(contextMenuEvent(rig, .rightMouseUp, windowNumber: 0))
                chooseMenuItem(rig, titled: "Review and Run\u{2026}")
            }
        }
        assertRefused(rig, "Return while app-control runs a request") {
            rig.asAppControl {
                makeCurrent(contextMenuEvent(rig, .keyDown, windowNumber: 0))
                chooseMenuItem(rig, titled: "Review and Run\u{2026}")
            }
        }
        XCTAssertEqual(rig.sent.refusalReports, [.menu, .menu, .menu, .menu])
    }

    func testM2_9_aKeyStampedByAppControlOrOfAnotherWindowDoesNotChooseReviewAndRun() throws {
        let rig = makeOfferCard()
        let snapshot = try XCTUnwrap(rig.card.currentSnapshot())
        let other = makeHostWindow()

        assertRefused(rig, "a stamped Return") {
            let stamped = rig.key(36, "\r", appControl: true)
            XCTAssertFalse(rig.card.performReview(snapshot, event: stamped, fromMenu: true))
        }
        assertRefused(rig, "a Return typed in another window") {
            let event = contextMenuEvent(rig, .keyDown, windowNumber: other.windowNumber)
            XCTAssertFalse(rig.card.performReview(snapshot, event: event, fromMenu: true))
        }
    }

    func testM2_9_aRightButtonReleaseIsNoGestureForRunNowOrForAReviewThatDidNotComeFromTheMenu() throws {
        let rig = makeOfferCard()
        let snapshot = try XCTUnwrap(rig.card.currentSnapshot())

        assertRefused(rig, "run now by a right-button release") {
            let event = contextMenuEvent(rig, .rightMouseUp)
            XCTAssertFalse(rig.card.performRunNow(snapshot, event: event))
        }
        assertRefused(rig, "review, not from the menu, by a right-button release") {
            let event = contextMenuEvent(rig, .rightMouseUp)
            XCTAssertFalse(rig.card.performReview(snapshot, event: event))
        }
    }

    func testM2_9_theMenuIsStillCopyAndReviewAndRunAndHasNoRunNow() throws {
        let rig = makeOfferCard()

        let menu = try XCTUnwrap(rig.card.makeMenu())

        XCTAssertEqual(menu.items.map(\.title), menuTitles)
        XCTAssertFalse(menu.items.contains { $0.title.localizedCaseInsensitiveContains("run now") })
    }
}

/// A view that is on top of what is under it but lets every click through (as a hidden jump-to-bottom pill does).
private final class PassThroughOverlay: NSView {
    override func hitTest(_ point: NSPoint) -> NSView? { nil }
}

// Follow-ups to the gesture guard and the "whole command visible" rule, judged from outside:
//   * the one-second guard follows the run icon as the pointer sees it, on screen: a window that moves under a
//     stationary pointer costs the click that follows it, just as a card that moves in its window does;
//   * a gesture the guard refuses says why on the card ("Just appeared: try again in a moment"), in the part of
//     the card app-control cannot read, until the guard has passed;
//   * ⌘+click runs only a command nothing is drawn over: a view over any part of the command text, or a sheet,
//     refuses it with the "scroll into view" reason and sends nothing.
final class CommandOfferGuardFollowupTests: RunCommandTestCase {

    private typealias Fx = CardOfferFixtures

    // MARK: Helpers

    private func assertBothClicksDoNothing(_ rig: OfferCardRig, _ when: String, file: StaticString = #filePath,
                                           line: UInt = #line) {
        rig.commandClick()
        rig.shiftClick()
        rig.assertNothingHappened(when, file: file, line: line)
    }

    private func assertBothClicksWork(_ rig: OfferCardRig, _ when: String, file: StaticString = #filePath,
                                      line: UInt = #line) {
        let starts = rig.sent.cardOfferStarts.count
        let reviews = rig.log.reviews.count
        rig.shiftClick()   // first: a run makes the card refuse everything else while its start waits
        XCTAssertEqual(rig.log.reviews.count, reviews + 1, "Shift+click \(when) opens the review", file: file, line: line)
        XCTAssertEqual(rig.sent.cardOfferStarts.count, starts, "Shift+click \(when) sends nothing", file: file, line: line)
        rig.commandClick()
        XCTAssertEqual(rig.sent.cardOfferStarts.count, starts + 1, "\u{2318}+click \(when) runs", file: file, line: line)
        XCTAssertEqual(rig.log.reviews.count, reviews + 1, "\u{2318}+click \(when) opens no review", file: file, line: line)
    }

    private func spin(_ seconds: TimeInterval = 0.02) { RunLoop.current.run(until: Date().addingTimeInterval(seconds)) }

    private func moveWindow(_ rig: OfferCardRig, dx: CGFloat = 120, dy: CGFloat = 45) {
        let before = rig.window.frame.origin
        rig.window.setFrameOrigin(NSPoint(x: before.x + dx, y: before.y + dy))
        XCTAssertNotEqual(rig.window.frame.origin, before, "harness: the window moved")
    }

    private func commandField(_ rig: OfferCardRig) throws -> NSTextField {
        try XCTUnwrap(RunViews.label("command-offer-command", in: rig.card), "the card shows its command")
    }

    private func strings(in value: Any) -> [String] {
        switch value {
        case let s as String: return [s]
        case let d as [String: Any]: return d.values.flatMap { strings(in: $0) }
        case let a as [Any]: return a.flatMap { strings(in: $0) }
        default: return []
        }
    }

    // MARK: The guard follows the window (c)

    func testAWindowThatMovedUnderAStationaryPointerGivesTheRunIconItsFirstSecondAgain() {
        let extras: [Notification.Name?] = [nil, NSWindow.didMoveNotification, NSWindow.didChangeScreenNotification,
                                            NSWindow.didEndLiveResizeNotification]
        for extra in extras {
            let rig = makeOfferCard()
            moveWindow(rig)
            if let extra { NotificationCenter.default.post(name: extra, object: rig.window) }
            spin()
            let moved = rig.clock.date
            let what = extra.map { "after the window moved and \($0.rawValue) was posted" } ?? "after the window moved"

            assertBothClicksDoNothing(rig, "at once \(what)")
            rig.clock.date = moved.addingTimeInterval(0.5)
            assertBothClicksDoNothing(rig, "0.5 s \(what)")
            rig.clock.date = moved.addingTimeInterval(0.99)
            assertBothClicksDoNothing(rig, "0.99 s \(what)")

            rig.clock.date = moved.addingTimeInterval(1.0)
            assertBothClicksWork(rig, "1.0 s \(what)")
            XCTAssertTrue(rig.sent.refusalReports.isEmpty, "waiting out the guard is not a refusal")
        }
    }

    func testAWindowMoveNoNotificationHasReachedYetStillRefusesTheNextClick() {
        let rig = makeOfferCard()
        let moved = rig.clock.date

        // No run loop turn between the move and the click: whatever the window posted has not been delivered.
        moveWindow(rig, dx: -200, dy: 80)
        assertBothClicksDoNothing(rig, "for the first gesture after an unannounced window move")

        spin()   // the notice arrives late; it must not make things worse or better
        rig.clock.date = moved.addingTimeInterval(0.99)
        assertBothClicksDoNothing(rig, "0.99 s after the window moved")
        rig.clock.date = moved.addingTimeInterval(1.0)
        assertBothClicksWork(rig, "1.0 s after the window moved")
    }

    func testAWindowThatMovesBetweenMouseDownAndMouseUpDoesNothing() {
        for (name, modifiers) in [("\u{2318}+click", NSEvent.ModifierFlags.command), ("Shift+click", .shift)] {
            let rig = makeOfferCard()

            rig.down(modifiers)
            moveWindow(rig)
            spin()
            rig.up(modifiers)

            rig.assertNothingHappened("for a \(name) whose window moved before the release")
        }
    }

    func testAWindowNotificationWithNoMoveDoesNotCostTheClickItsFirstSecond() {
        let names = [NSWindow.didMoveNotification, NSWindow.didChangeScreenNotification,
                     NSWindow.didEndLiveResizeNotification]
        for name in names {
            let rig = makeOfferCard()
            // Let the window server's own late notifications for a fresh window (occlusion, screen) land first:
            // one of those restarts the guard on a CI runner, and this test is about the posted one.
            spin(0.3)
            rig.clock.date = rig.clock.date.addingTimeInterval(1.0)
            let origin = rig.window.frame.origin

            NotificationCenter.default.post(name: name, object: rig.window)
            spin()

            XCTAssertEqual(rig.window.frame.origin, origin, "harness: nothing moved")
            assertBothClicksWork(rig, "after \(name.rawValue) with the window where it was")
        }
    }

    func testAMoveOfAnotherWindowDoesNotTouchTheCardsGuard() {
        let rig = makeOfferCard()
        let other = makeHostWindow()

        other.setFrameOrigin(NSPoint(x: other.frame.origin.x + 300, y: other.frame.origin.y + 10))
        NotificationCenter.default.post(name: NSWindow.didMoveNotification, object: other)
        spin()

        assertBothClicksWork(rig, "after another window moved")
    }

    func testALayoutThatMovesNothingOnScreenDoesNotCostTheClickItsFirstSecond() {
        let rig = makeOfferCard()

        for _ in 0..<3 { rig.relayout() }
        rig.setWidth(520)

        assertBothClicksWork(rig, "after layouts that moved nothing")
    }

    // MARK: Why a gesture did nothing in the guard (d)

    private struct Gesture {
        let name: String
        let runsNow: Bool
        let act: (OfferCardRig) -> Void
    }

    private let gestures: [Gesture] = [
        Gesture(name: "Shift+click", runsNow: false) { $0.shiftClick() },
        Gesture(name: "\u{2318}+click", runsNow: true) { $0.commandClick() },
        Gesture(name: "\u{2303}Return", runsNow: true) { $0.card.keyDown(with: $0.key(36, "\r", [.control])) },
        Gesture(name: "Return", runsNow: false) { $0.card.keyDown(with: $0.key(36, "\r")) },
        Gesture(name: "Space", runsNow: false) { $0.card.keyDown(with: $0.key(49, " ")) },
    ]

    func testAGestureTheGuardRefusesSaysWhyOnTheCardAndSendsNothing() {
        for gesture in gestures {
            let rig = makeOfferCard(settle: false)
            rig.setClock(secondsAfterAppearance: 0.3)

            gesture.act(rig)

            rig.assertNothingHappened("for \(gesture.name) in the first second")
            XCTAssertEqual(rig.card.statusText, CommandOfferFeedbackText.text(for: .guardNotPassed), gesture.name)
            XCTAssertEqual(CommandOfferFeedbackText.text(for: .guardNotPassed), "Just appeared: try again in a moment")
            XCTAssertTrue(rig.visibleTexts.contains(CommandOfferFeedbackText.text(for: .guardNotPassed)), "\(gesture.name): on screen: \(rig.visibleTexts)")
            XCTAssertTrue(rig.sent.refusalReports.isEmpty, "\(gesture.name): waiting out the guard is not reported as a refusal")
        }
    }

    func testAPlainClickInTheFirstSecondIsNoGestureAndSaysNothing() {
        let rig = makeOfferCard(settle: false)
        rig.setClock(secondsAfterAppearance: 0.3)

        rig.click()

        rig.assertNothingHappened("for a plain click")
        XCTAssertEqual(rig.card.statusText, "")
    }

    func testTheGuardsReasonClearsWhenTheNextGestureThatPassesTheGuardIsMade() {
        for gesture in gestures {
            let rig = makeOfferCard(settle: false)
            rig.setClock(secondsAfterAppearance: 0.3)
            gesture.act(rig)
            XCTAssertEqual(rig.card.statusText, CommandOfferFeedbackText.text(for: .guardNotPassed), "harness: \(gesture.name)")
            let starts = rig.sent.cardOfferStarts.count
            let reviews = rig.log.reviews.count

            rig.setClock(secondsAfterAppearance: 1.0)
            gesture.act(rig)

            if gesture.runsNow {
                XCTAssertEqual(rig.sent.cardOfferStarts.count, starts + 1, "\(gesture.name) runs once the guard has passed")
            } else {
                XCTAssertEqual(rig.log.reviews.count, reviews + 1, "\(gesture.name) opens the review once the guard has passed")
            }
            XCTAssertEqual(rig.card.statusText, "", "\(gesture.name): the reason is gone")
            XCTAssertFalse(rig.visibleTexts.contains(CommandOfferFeedbackText.text(for: .guardNotPassed)), "\(gesture.name): and off the screen")
        }
    }

    func testTheGuardsReasonStaysWhileTheGuardHoldsAndClearsByItselfOnceItHasPassed() {
        let rig = makeOfferCard(settle: false)
        rig.setClock(secondsAfterAppearance: 0.3)
        rig.commandClick()
        XCTAssertEqual(rig.card.statusText, CommandOfferFeedbackText.text(for: .guardNotPassed), "harness")

        spin(1.3)   // the card's own timer runs on real time; the card's clock has not reached a second
        XCTAssertEqual(rig.card.statusText, CommandOfferFeedbackText.text(for: .guardNotPassed), "the guard still holds")

        rig.setClock(secondsAfterAppearance: 1.0)
        spin(1.3)

        XCTAssertEqual(rig.card.statusText, "", "no gesture was made, and the reason went when the guard passed")
        XCTAssertFalse(rig.visibleTexts.contains(CommandOfferFeedbackText.text(for: .guardNotPassed)))
    }

    func testTheGuardsReasonIsDrawnInsideThePartOfTheCardAppControlCannotRead() throws {
        let rig = makeOfferCard(settle: false)
        rig.setClock(secondsAfterAppearance: 0.3)
        rig.commandClick()
        rig.relayout()
        let status = try XCTUnwrap(RunViews.label("command-offer-status", in: rig.card))
        XCTAssertEqual(status.stringValue, CommandOfferFeedbackText.text(for: .guardNotPassed), "harness: the reason is drawn")
        XCTAssertTrue(RunViews.isVisible(status), "harness: and shown")
        let outcome = try XCTUnwrap(RunViews.first(CommandOfferOutcomeView.self, in: rig.card))

        XCTAssertTrue(status.isDescendant(of: outcome), "the status line is inside the outcome container")
        XCTAssertTrue(AppControlAX.isWithheld(status, allowsSynthetic: false))
        XCTAssertNil(AppControlAX.text(of: status, allowsSynthetic: false))
        let content = try XCTUnwrap(rig.window.contentView)
        let hits = AppControlAX.hits(under: content, in: rig.window, allowsSynthetic: false).compactMap(\.text)
        let dump = strings(in: AppControlAX.dump(content, 0, allowsSynthetic: false))
        XCTAssertFalse((hits + dump).contains { $0.contains("Just appeared") }, "app-control reads the reason: \(hits + dump)")
        let point = status.convert(NSPoint(x: status.bounds.midX, y: status.bounds.midY), to: nil)
        let report = AppControlHitTest.report(in: rig.window, at: point, allowsSynthetic: false)
        XCTAssertFalse(strings(in: report).contains { $0.contains("Just appeared") }, "the hit-test report carries the reason")
        XCTAssertFalse(strings(in: report).contains("CommandOfferOutcomeView"), "or names the outcome container: \(report)")

        XCTAssertFalse(AppControlAX.isWithheld(status, allowsSynthetic: true), "the QA instance reads it")
        XCTAssertEqual(AppControlAX.text(of: status, allowsSynthetic: true), CommandOfferFeedbackText.text(for: .guardNotPassed))
    }

    // MARK: The window-move notice (c)

    func testACommandClickRightAfterAWindowMoveNoticeAlone_noLayoutNoScroll_isRefused() {
        let rig = makeOfferCard()

        moveWindow(rig)
        NotificationCenter.default.post(name: NSWindow.didMoveNotification, object: rig.window)
        spin(0.05)   // the notice and nothing else: no layout pass, no scroll

        rig.commandClick()
        rig.assertNothingHappened("for a \u{2318}+click straight after the window moved")
        XCTAssertEqual(rig.card.statusText, CommandOfferFeedbackText.text(for: .guardNotPassed))
    }

    /// Nobody gestures between the notice and the clock reaching a second after it, so only the notice itself can
    /// have said when the window moved: without it the card first looks at the next gesture, a second too late.
    func testTheWindowMoveNoticeItselfStartsTheGuardAtTheMoment() {
        for name in [NSWindow.didMoveNotification, NSWindow.didChangeScreenNotification, NSWindow.didEndLiveResizeNotification] {
            let rig = makeOfferCard()
            let moved = rig.clock.date

            moveWindow(rig)
            NotificationCenter.default.post(name: name, object: rig.window)
            spin(0.05)
            rig.clock.date = moved.addingTimeInterval(0.5)
            spin(0.02)
            rig.clock.date = moved.addingTimeInterval(1.0)   // no gesture was made in between

            rig.commandClick()

            XCTAssertEqual(rig.sent.cardOfferStarts.count, 1,
                           "a second after \(name.rawValue) the guard has passed: the notice, not the click, said when it moved")
        }
    }

    // MARK: A synthetic click is judged by the person-only gate before the guard (d)

    func testASyntheticCommandClickInTheFirstSecondIsRefusedAndReportedAndSaysNothingOnTheCard() {
        let rig = makeOfferCard(settle: false)
        rig.setClock(secondsAfterAppearance: 0.3)
        let height = rig.card.frame.height

        rig.asAppControl { rig.commandClick() }

        XCTAssertEqual(rig.sent.anyStartCount, 0, "nothing ran")
        XCTAssertTrue(rig.log.reviews.isEmpty)
        XCTAssertTrue(rig.log.menus.isEmpty)
        XCTAssertEqual(rig.sent.refusalReports, [.run], "the synthetic click is reported as refused")
        XCTAssertEqual(rig.card.statusText, "", "the guard's reason is not shown for a click that was never a person's")
        XCTAssertFalse(rig.visibleTexts.contains { $0.contains("Just appeared") }, "\(rig.visibleTexts)")
        rig.relayout()
        XCTAssertEqual(rig.card.frame.height, height, accuracy: 0.5, "the card did not grow to make room for a reason")
    }

    func testASyntheticClickInTheFirstSecondDoesNotStopAPersonsClickFromBeingToldWhy() {
        let rig = makeOfferCard(settle: false)
        rig.setClock(secondsAfterAppearance: 0.3)
        rig.asAppControl { rig.commandClick() }

        rig.commandClick()

        XCTAssertEqual(rig.card.statusText, CommandOfferFeedbackText.text(for: .guardNotPassed), "a person is still told the card just appeared")
        XCTAssertEqual(rig.sent.refusalReports, [.run], "and a person's click is not another refusal")
        XCTAssertEqual(rig.sent.anyStartCount, 0)
    }

    // MARK: The guard's reason is not re-checked while the card is not seen (d)

    /// Shows the guard's reason for a person's click at 0.3 s, then sends the card out of sight with `away`, lets
    /// real time and the card's clock run well past a second, and brings it back with `back`.
    private func assertGuardReasonWaitsOutOfSightAndClearsOnceSeenAgainPastTheGuard(
        _ rig: OfferCardRig, _ what: String, away: () -> Void, back: () -> Void,
        file: StaticString = #filePath, line: UInt = #line
    ) {
        rig.setClock(secondsAfterAppearance: 0.3)
        rig.commandClick()
        XCTAssertEqual(rig.card.statusText, CommandOfferFeedbackText.text(for: .guardNotPassed), "harness: \(what)", file: file, line: line)

        away()
        rig.setClock(secondsAfterAppearance: 5)
        spin(1.3)   // the card's own timer runs on real time
        XCTAssertEqual(rig.card.statusText, CommandOfferFeedbackText.text(for: .guardNotPassed),
                       "\(what): nobody saw the card, so the reason stands however long it was away", file: file, line: line)
        XCTAssertTrue(rig.sent.refusalReports.isEmpty, file: file, line: line)

        back()
        XCTAssertEqual(rig.card.statusText, CommandOfferFeedbackText.text(for: .guardNotPassed),
                       "\(what): it has just been seen again, so the guard is counting afresh", file: file, line: line)
        spin(0.2)
        XCTAssertEqual(rig.card.statusText, CommandOfferFeedbackText.text(for: .guardNotPassed), "\(what): still counting", file: file, line: line)

        rig.advance(CommandOfferStore.renderGuardInterval)
        spin(1.3)

        XCTAssertEqual(rig.card.statusText, "", "\(what): seen for a second, the reason clears by itself", file: file, line: line)
        XCTAssertFalse(rig.visibleTexts.contains(CommandOfferFeedbackText.text(for: .guardNotPassed)), file: file, line: line)
    }

    func testTheGuardReasonStandsWhileTheCardIsOutOfItsWindowAndClearsAfterASecondBackInIt() throws {
        let rig = makeOfferCard(settle: false)
        let host = try XCTUnwrap(rig.card.superview)

        assertGuardReasonWaitsOutOfSightAndClearsOnceSeenAgainPastTheGuard(
            rig, "out of the window", away: { rig.card.removeFromSuperview() }, back: { rig.putCardBack(into: host) })
    }

    func testTheGuardReasonStandsWhileTheCardIsScrolledOutOfSightAndClearsAfterASecondBackInView() {
        let rig = makeOfferCard(settle: false, scroll: OfferCardScroll(viewport: 300, documentHeight: 2000, cardTop: 10))

        assertGuardReasonWaitsOutOfSightAndClearsOnceSeenAgainPastTheGuard(
            rig, "scrolled away", away: { rig.scroll(to: 1000) }, back: { rig.scroll(to: 0) })
    }

    // MARK: Nothing drawn over the command text (d)

    /// A button, as the transcript's jump-to-bottom button is, over `rect` (in the command text's coordinates), in `host`.
    @discardableResult
    private func cover(_ rig: OfferCardRig, _ rect: NSRect, in host: NSView? = nil) throws -> NSButton {
        let field = try commandField(rig)
        let host = try host ?? XCTUnwrap(rig.card.superview)
        let button = NSButton(frame: field.convert(rect, to: host))
        button.title = "Jump"
        host.addSubview(button, positioned: .above, relativeTo: nil)
        return button
    }

    /// A ⌘+click on a command something is drawn over sends nothing and says so: a view over it is `.covered`
    /// (distinct from a command cut off by the scroll view, which is `.notWhollyOnScreen`).
    private func assertCommandClickRefusedAsHidden(_ rig: OfferCardRig, _ what: String,
                                                   accepting reasons: [CommandOfferRefusal] = [.covered],
                                                   file: StaticString = #filePath, line: UInt = #line) {
        rig.commandClick()
        XCTAssertEqual(rig.sent.anyStartCount, 0, "\(what): a start was sent", file: file, line: line)
        XCTAssertTrue(rig.sent.frames.isEmpty, "\(what): frames went out: \(rig.sent.frames)", file: file, line: line)
        let matched = reasons.first { rig.card.statusLine == .refusal($0) }
        XCTAssertNotNil(matched, "\(what): the status line is \(rig.card.statusLine), not one of \(reasons)", file: file, line: line)
        if let matched {
            XCTAssertEqual(rig.card.statusText, CommandOfferFeedbackText.text(for: matched), what, file: file, line: line)
        }
    }

    func testAViewDrawnOverPartOfTheCommandTextRefusesCommandClickAndRemovingItLetsItRun() throws {
        let rig = makeOfferCard()
        let field = try commandField(rig)
        let b = field.bounds
        let overlay = try cover(rig, NSRect(x: b.minX + 20, y: b.minY, width: 60, height: b.height))

        assertCommandClickRefusedAsHidden(rig, "a button over part of the command")
        rig.advance(1.5)
        assertCommandClickRefusedAsHidden(rig, "a button over part of the command, a second time")

        overlay.removeFromSuperview()
        rig.commandClick()

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "with the button gone \u{2318}+click runs")
        XCTAssertEqual(rig.sent.cardOfferStarts.first?.gesture, .cmdRun)
        XCTAssertEqual(rig.card.statusText, "")
    }

    func testAViewOverOnlyACornerOfTheCommandTextRefusesCommandClick() throws {
        let size: CGFloat = 4
        for corner in ["bottom-left", "bottom-right", "top-left", "top-right"] {
            let rig = makeOfferCard()
            let b = try commandField(rig).bounds
            let x = corner.hasSuffix("left") ? b.minX : b.maxX - size
            let y = corner.hasPrefix("bottom") ? b.minY : b.maxY - size
            try cover(rig, NSRect(x: x, y: y, width: size, height: size))

            assertCommandClickRefusedAsHidden(rig, "a view over the \(corner) corner")
        }
    }

    func testAViewOverOnlyTheCentreLineOfTheCommandTextRefusesCommandClick() throws {
        let rig = makeOfferCard()
        let b = try commandField(rig).bounds
        try cover(rig, NSRect(x: b.midX - 10, y: b.midY - 3, width: 20, height: 6))

        assertCommandClickRefusedAsHidden(rig, "a view over the middle of the command")
    }

    func testAShiftClickStillOpensTheReviewWhileSomethingCoversTheCommand() throws {
        let rig = makeOfferCard()
        try cover(rig, try commandField(rig).bounds)

        rig.shiftClick()

        XCTAssertEqual(rig.log.reviews.count, 1, "the review shows the whole command whatever is over the card")
        XCTAssertEqual(rig.sent.anyStartCount, 0)
    }

    func testAViewOverTheCardButNotOverTheCommandTextDoesNotRefuseCommandClick() throws {
        let rig = makeOfferCard()
        let host = try XCTUnwrap(rig.card.superview)
        let field = try commandField(rig)
        let fieldFrame = field.convert(field.bounds, to: host)
        let iconFrame = rig.icon.convert(rig.icon.bounds, to: host).insetBy(dx: -2, dy: -2)
        XCTAssertFalse(iconFrame.intersects(fieldFrame), "harness: the icons are not over the command")
        let overlay = NSButton(frame: iconFrame)
        overlay.title = "x"
        host.addSubview(overlay, positioned: .above, relativeTo: nil)

        rig.commandClick()

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "a view over the icons only leaves \u{2318}+click working")
        XCTAssertEqual(rig.card.statusText, "")
    }

    func testAViewThatLetsEveryClickThroughDoesNotCountAsCoveringTheCommand() throws {
        let rig = makeOfferCard()
        let host = try XCTUnwrap(rig.card.superview)
        let overlay = PassThroughOverlay(frame: host.bounds)
        host.addSubview(overlay, positioned: .above, relativeTo: nil)

        rig.commandClick()

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1)
        XCTAssertEqual(rig.card.statusText, "")
    }

    func testAViewOverTheCommandInAWindowAboveTheTranscriptRefusesCommandClickToo() throws {
        let rig = makeOfferCard(scroll: OfferCardScroll(viewport: 400, documentHeight: 1000, cardTop: 100))
        let content = try XCTUnwrap(rig.window.contentView)
        rig.commandClick()
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "harness: the card in its scroll view runs")
        rig.releasePendingStart()
        rig.sent.frames.removeAll()
        rig.advance(1.5)
        let b = try commandField(rig).bounds

        let overlay = try cover(rig, NSRect(x: b.midX - 20, y: b.minY, width: 40, height: b.height), in: content)
        assertCommandClickRefusedAsHidden(rig, "a button over the transcript, over the command")

        overlay.removeFromSuperview()
        rig.commandClick()
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "and it runs again with the button gone")
        XCTAssertEqual(rig.card.statusText, "")
    }

    func testASheetAttachedToTheWindowRefusesCommandClickUntilItIsGone() throws {
        let rig = makeOfferCard()
        let sheet = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 300, height: 120), styleMask: [.titled],
                             backing: .buffered, defer: false)
        sheet.isReleasedWhenClosed = false
        addTeardownBlock { sheet.close() }

        rig.window.beginSheet(sheet, completionHandler: nil)
        XCTAssertNotNil(rig.window.attachedSheet, "harness: the sheet is attached")

        // A sheet is another window, not a view: either reason is a fair reading of "something is over it".
        assertCommandClickRefusedAsHidden(rig, "a sheet on the card's window", accepting: [.covered, .notWhollyOnScreen])

        rig.window.endSheet(sheet)
        spin(0.6)
        XCTAssertNil(rig.window.attachedSheet, "harness: the sheet is gone")
        rig.advance(1.5)
        rig.commandClick()

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "with the sheet gone \u{2318}+click runs")
    }
}
