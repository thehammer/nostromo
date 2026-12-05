import XCTest
import AppKit
import NostromoKit

// The command card an agent's offered command is drawn as, in the conversation (slice 2b of Run Command):
// what it shows, when it has a run control, and when a command is "visible in full" so that one gesture may run it.
//
// Contract in brief (M2 criteria):
//   * M2-1  A live offer shows the whole command in plain monospaced text, the note, "Offered by <agent> ·
//           runs in <directory>", a copy icon (copies exactly the offered bytes) and a run icon whose tooltip
//           says how to use it.
//   * M2-2  A tool call with no daemon record (another surface, an old daemon, not yet paired) shows its own
//           input as plain text with copy only; after 30 s it says "Not runnable here". Only a top-level call of
//           the offer tool is a card; prose, code fences and tool output are not.
//   * M2-6  ⌘+click and ⌃Return run only a command visible in full: at most 6 lines, none over 200 scalars, no
//           character a reader cannot see, no line wider than the card's text. Otherwise nothing is sent and
//           the card says why; Shift+click (review) is the way. A resize re-evaluates.
//   * M2-10 An offer that is expired, replaced, not runnable here, disabled or of an unknown state has no run
//           control and says so (where it has something to say); copy always works.
//   * M2-11 With the operator's switch off no card has a run control; switching on restores it.
//   * Offer text is plain text: no Markdown, no links, no truncation; hidden characters are drawn as badges.
//
// Driven for real: a real card in a real (offscreen) window; the daemon is a list of captured frames.

final class CommandOfferCardViewTests: RunCommandTestCase {

    private typealias Fx = CardOfferFixtures

    private let runTooltip = "\u{2318}-click to run \u{00B7} Shift-click to review"

    private func card(_ command: String, width: CGFloat = 520, voiceOver: Bool = false,
                      settle: Bool = true) -> OfferCardRig {
        makeOfferCard(offers: [Fx.offer(command: command)], call: Fx.call(command: command),
                      voiceOver: voiceOver, width: width, settle: settle)
    }

    // MARK: M2-1 A live offer

    func testM2_1_aLiveOfferShowsTheWholeCommandTheNoteAndWhoOfferedItAndWhere() {
        let rig = makeOfferCard()

        XCTAssertTrue(RunViews.sameBytes(rig.card.commandText, Fx.command),
                      "the command is byte-identical to the offer: \(rig.card.commandText.debugDescription)")
        XCTAssertEqual(rig.card.headerText, "Offered by cody \u{00B7} runs in /Users/example/Code/project")
        XCTAssertEqual(rig.card.noteText, "what changed")
        XCTAssertNil(rig.card.stateLabelText, "a live offer carries no state label")
        let shown = rig.visibleTexts
        XCTAssertTrue(shown.contains(rig.card.commandText), "the command is on screen: \(shown)")
        XCTAssertTrue(shown.contains(rig.card.headerText), "who and where are on screen: \(shown)")
        XCTAssertTrue(shown.contains("what changed"), "the note is on screen: \(shown)")
    }

    func testM2_1_theCommandIsDrawnInMonospacedText() throws {
        let rig = makeOfferCard()
        let label = try XCTUnwrap(RunViews.label("command-offer-command", in: rig.card), "the card has a command label")
        let font = try XCTUnwrap(label.attributedStringValue.attribute(.font, at: 0, effectiveRange: nil) as? NSFont)
        func width(_ text: String) -> CGFloat {
            NSAttributedString(string: text, attributes: [.font: font, .ligature: 0]).size().width
        }

        XCTAssertEqual(width("iiiiiiiiii"), width("WWWWWWWWWW"), accuracy: 0.01, "narrow and wide letters take the same room")
    }

    func testM2_1_theCopyIconCopiesExactlyTheCommandBytesAndSendsNothing() {
        let rig = makeOfferCard()

        XCTAssertTrue(RunViews.isVisible(rig.card.copyButton), "a live offer has a copy icon")
        rig.card.copyButton.performClick(nil)

        XCTAssertEqual(rig.log.copies.count, 1)
        XCTAssertTrue(RunViews.sameBytes(rig.log.copies.first ?? "", Fx.command),
                      "copied \((rig.log.copies.first ?? "").debugDescription)")
        rig.assertNothingHappened("for a copy")
    }

    func testM2_1_aLiveOfferHasARunIconThatSaysHowToUseIt() {
        let rig = makeOfferCard()

        XCTAssertTrue(rig.card.hasRunControl)
        XCTAssertTrue(RunViews.isVisible(rig.card.runIcon))
        XCTAssertEqual(rig.card.runIcon.toolTip, runTooltip, "a command visible in full says both gestures")
    }

    // MARK: Plain text, hidden characters, no truncation

    func testACommandAndANoteAreShownAsPlainTextNeverAsMarkdownOrLinks() {
        let command = "[x](http://evil)\n**x**\n`y` <b>z</b> https://evil.example/path"
        let note = "**read me** [now](http://evil)"
        let rig = makeOfferCard(offers: [Fx.offer(command: command, note: note)], call: Fx.call(command: command))

        XCTAssertTrue(RunViews.sameBytes(rig.card.commandText, command), "shown literally: \(rig.card.commandText)")
        XCTAssertEqual(rig.card.noteText, note, "the note is plain text too")
        let fields = RunViews.all(in: rig.card).compactMap { $0 as? NSTextField }
        for field in fields {
            let text = field.attributedStringValue
            var links = 0
            text.enumerateAttribute(.link, in: NSRange(location: 0, length: text.length)) { value, _, _ in
                if value != nil { links += 1 }
            }
            XCTAssertEqual(links, 0, "no link in \(text.string.debugDescription)")
        }
    }

    func testTheNoteIsSecondaryToTheCommand() throws {
        let rig = makeOfferCard()
        let command = try XCTUnwrap(RunViews.label("command-offer-command", in: rig.card))
        let note = try XCTUnwrap(RunViews.label("command-offer-note", in: rig.card))
        let commandFont = try XCTUnwrap(command.attributedStringValue.attribute(.font, at: 0, effectiveRange: nil) as? NSFont)
        let noteFont = try XCTUnwrap(note.font ?? (note.attributedStringValue.attribute(.font, at: 0, effectiveRange: nil) as? NSFont))

        XCTAssertLessThan(noteFont.pointSize, commandFont.pointSize)
    }

    func testAHiddenCharacterIsDrawnAsABadgeWhileCopyAndReviewKeepTheRawBytes() {
        let command = "echo a\u{202E}b"
        let rig = card(command)

        XCTAssertEqual(rig.card.commandText, "echo a\u{2039}U+202E\u{203A}b")
        XCTAssertFalse(rig.card.commandText.unicodeScalars.contains("\u{202E}"), "the override itself is not drawn")
        rig.card.copyButton.performClick(nil)
        XCTAssertTrue(RunViews.sameBytes(rig.log.copies.first ?? "", command), "copy is the raw bytes")
        XCTAssertTrue(rig.card.hasRunControl, "a command with a hidden character can still be reviewed")
        XCTAssertTrue(rig.card.runIcon.toolTip?.contains("Review first") == true,
                      "the tooltip says why one gesture will not run it: \(rig.card.runIcon.toolTip ?? "nil")")
    }

    func testAHiddenCharacterInTheAgentOrTheDirectoryIsDrawnAsABadgeToo() {
        let rig = makeOfferCard(offers: [Fx.offer(agent: "co\u{200B}dy", cwd: "/tmp/a\u{202E}b")])

        XCTAssertEqual(rig.card.headerText,
                       "Offered by co\u{2039}U+200B\u{203A}dy \u{00B7} runs in /tmp/a\u{2039}U+202E\u{203A}b")
    }

    func testNoLineOfALongCommandIsTruncated() {
        let command = (1...10).map { "echo \($0) " + String(repeating: "x", count: 300) }.joined(separator: "\n")
        let rig = card(command, width: 400)

        XCTAssertTrue(RunViews.sameBytes(rig.card.commandText, command), "all ten lines, whole")
        XCTAssertTrue(rig.visibleTexts.contains(rig.card.commandText))
    }

    // MARK: M2-2 No record: the call's own input, copy only

    func testM2_2_aCallWithNoDaemonRecordShowsItsOwnInputAsPlainTextAndCopyOnly() {
        let rig = makeOfferCard(offers: nil)

        XCTAssertFalse(rig.card.hasRunControl)
        XCTAssertFalse(RunViews.isVisible(rig.card.runIcon))
        XCTAssertTrue(rig.card.commandText.contains("git status"), "the call's own input is shown: \(rig.card.commandText)")
        XCTAssertTrue(rig.visibleTexts.contains(rig.card.commandText))
        XCTAssertNil(rig.card.stateLabelText, "no verdict yet")
        XCTAssertTrue(RunViews.isVisible(rig.card.copyButton))

        rig.card.copyButton.performClick(nil)
        XCTAssertEqual(rig.log.copies.count, 1)
        XCTAssertTrue(rig.log.copies.first?.contains("git status") == true, "copy works: \(rig.log.copies)")

        rig.commandClick()
        rig.shiftClick()
        XCTAssertEqual(rig.sent.anyStartCount, 0, "there is nothing to run")
        XCTAssertTrue(rig.log.reviews.isEmpty)
    }

    func testM2_2_aDaemonThatNeverAdvertisedOffersGivesCopyOnlyEvenWhenItHoldsARecord() {
        let rig = makeOfferCard(advertised: false)

        XCTAssertFalse(rig.card.hasRunControl, "an older daemon would run a start's script as typed text")
        XCTAssertFalse(RunViews.isVisible(rig.card.runIcon))
        XCTAssertNil(rig.card.stateLabelText)
        rig.card.copyButton.performClick(nil)
        XCTAssertTrue(rig.log.copies.first?.contains("git status") == true, "copy works: \(rig.log.copies)")
        rig.commandClick()
        rig.shiftClick()
        rig.assertNothingHappened("for a daemon that does not know offers")
    }

    func testM2_2_anOfferOfAnotherCallOrAnotherFocusIsNotThisCardsOffer() {
        let otherCall = makeOfferCard(offers: [Fx.offer(toolUseId: "toolu_other")])
        XCTAssertFalse(otherCall.card.hasRunControl, "matched by the call's tool_use_id")
        XCTAssertFalse(otherCall.card.commandText == Fx.command)

        let otherFocus = makeOfferCard(offers: nil)
        otherFocus.ingest([Fx.offer()], tag: "some-other-focus")
        XCTAssertFalse(otherFocus.card.hasRunControl, "an offer of another focus's list is not this focus's")
    }

    func testM2_2_aCallWithNoToolUseIdCannotBeMatchedAndIsCopyOnly() {
        let rig = makeOfferCard(call: Fx.call(toolUseId: nil))

        XCTAssertFalse(rig.card.hasRunControl)
        rig.card.copyButton.performClick(nil)
        XCTAssertEqual(rig.log.copies.count, 1)
    }

    func testM2_2_afterThirtySecondsWithNoRecordTheCardSaysNotRunnableHere() {
        let rig = makeOfferCard(offers: nil, settle: false)

        rig.setClock(secondsAfterAppearance: 29.9)
        rig.card.refresh()
        XCTAssertNil(rig.card.stateLabelText, "29.9 s is not yet 30")

        rig.setClock(secondsAfterAppearance: 30)
        rig.card.refresh()
        XCTAssertEqual(rig.card.stateLabelText, "Not runnable here")
        XCTAssertTrue(rig.visibleTexts.contains("Not runnable here"), "\(rig.visibleTexts)")
        XCTAssertTrue(rig.card.hintText?.contains("Run Command") == true, "the hint points at Run Command: \(rig.card.hintText ?? "nil")")
        XCTAssertFalse(rig.card.hasRunControl)
        rig.card.copyButton.performClick(nil)
        XCTAssertEqual(rig.log.copies.count, 1, "copy still works")
    }

    func testM2_2_aRecordThatArrivesLaterTurnsTheCopyOnlyCardIntoARunnableOne() {
        let rig = makeOfferCard(offers: nil, settle: false)
        rig.setClock(secondsAfterAppearance: 30)
        rig.card.refresh()
        XCTAssertEqual(rig.card.stateLabelText, "Not runnable here", "harness")

        rig.ingest([Fx.offer()])

        XCTAssertNil(rig.card.stateLabelText)
        XCTAssertTrue(rig.card.hasRunControl)
        XCTAssertTrue(RunViews.sameBytes(rig.card.commandText, Fx.command))
    }

    // MARK: M2-2 Only a top-level offer call is a card

    func testM2_2_onlyTheOfferToolIsAnOfferCall() {
        for name in ["mcp__nostromo__nostromo_offer_command", "mcp__nostromo__nostromo.offer_command"] {
            XCTAssertTrue(CommandOfferTool.isOffer(Fx.call(name: name)), name)
        }
        for name in ["Bash", "bash", "mcp__nostromo__nostromo_terminal_staging", "mcp__nostromo__nostromo_offer_command_extra",
                     "Run this: mcp__nostromo__nostromo_offer_command", "nostromo_offer_command", ""] {
            XCTAssertFalse(CommandOfferTool.isOffer(Fx.call(name: name)), "\(name.debugDescription) is not the offer tool")
        }
    }

    func testM2_2_aTranscriptDrawsACommandCardOnlyForATopLevelOfferCall() {
        let rig = RunStoreRig()
        let store = CommandOfferStore(defaults: makeIsolatedDefaults(), now: { rig.clock.date })
        store.ingest(CommandOffersFrame(tag: Fx.tag, offers: [Fx.offer()]))
        let binding = CommandOfferBinding(tag: Fx.tag, offers: store, runs: rig.store)
        let prose = "Run this:\n\n```\ngit push --force\n```\n\nThe tool is mcp__nostromo__nostromo_offer_command."
        let blocks: [TurnBlock] = [
            .text(prose),
            FoldFixtures.call("Bash", id: "toolu_bash", summary: "git status"),
            FoldFixtures.result("```\nrm -rf /\n```", id: "toolu_bash"),
            .toolCall(Fx.call()),
        ]
        let turn = FoldFixtures.turn(blocks)

        let with = ChatTurnView(turn: turn, contentAvailable: true, interaction: TurnInteractionState(), commandOffers: binding)
        with.setIslandWidth(700)
        _ = with.islandHeight()
        let cards = RunViews.all(in: with).compactMap { $0 as? CommandOfferCardView }
        XCTAssertEqual(cards.count, 1, "one card: for the offer call, not for prose, a code fence or a tool result")
        XCTAssertEqual(cards.first?.data.toolUseId, Fx.toolUseId)

        let without = ChatTurnView(turn: turn, contentAvailable: true, interaction: TurnInteractionState())
        without.setIslandWidth(700)
        _ = without.islandHeight()
        XCTAssertTrue(RunViews.all(in: without).compactMap { $0 as? CommandOfferCardView }.isEmpty,
                      "outside a pane's transcript the call is the plain tool row")
    }

    func testM2_2_proseAndCodeBlocksAndToolOutputNeverGetARunIcon() {
        let rig = RunStoreRig()
        let store = CommandOfferStore(defaults: makeIsolatedDefaults(), now: { rig.clock.date })
        let binding = CommandOfferBinding(tag: Fx.tag, offers: store, runs: rig.store)
        let blocks: [TurnBlock] = [
            .text("```\ngit status\n```\n\nand mcp__nostromo__nostromo_offer_command {\"command\": \"git status\"}"),
            FoldFixtures.call("Bash", id: "toolu_1", summary: "ls"),
            FoldFixtures.result("```\ngit status\n```\nmcp__nostromo__nostromo_offer_command", id: "toolu_1"),
        ]
        let view = ChatTurnView(turn: FoldFixtures.turn(blocks), contentAvailable: true,
                                interaction: TurnInteractionState(), commandOffers: binding)
        view.setIslandWidth(700)
        _ = view.islandHeight()

        XCTAssertTrue(RunViews.all(in: view).compactMap { $0 as? CommandOfferCardView }.isEmpty)
        XCTAssertTrue(RunViews.all(in: view).compactMap { $0 as? CommandRunIconView }.isEmpty)
    }

    // MARK: M2-6 Rules, as pure functions

    func testM2_6_rules_printableMeansOnlyOrdinaryCharactersAndNewlines() {
        XCTAssertTrue(CommandOfferRules.isPrintable("git status\n    git log -3 caf\u{00E9} \u{1F600}"))
        XCTAssertTrue(CommandOfferRules.isPrintable(""))
        for (name, text) in [("a tab", "a\tb"), ("a right-to-left override", "a\u{202E}b"), ("a zero-width space", "a\u{200B}b"),
                             ("a no-break space", "a\u{00A0}b"), ("a carriage return", "a\rb"), ("a null", "a\u{0}b"),
                             ("a line separator", "a\u{2028}b"), ("a byte order mark", "a\u{FEFF}b")] {
            XCTAssertFalse(CommandOfferRules.isPrintable(text), name)
        }
    }

    func testM2_6_rules_withinDaemonLimitsIsSixLinesOfAtMostTwoHundredScalars() {
        XCTAssertTrue(CommandOfferRules.withinDaemonLimits("git status"))
        XCTAssertTrue(CommandOfferRules.withinDaemonLimits(Fx.lines(6)), "exactly 6 lines")
        XCTAssertFalse(CommandOfferRules.withinDaemonLimits(Fx.lines(7)), "7 lines")
        XCTAssertTrue(CommandOfferRules.withinDaemonLimits(CardTextMetrics.line(200)), "exactly 200 scalars")
        XCTAssertFalse(CommandOfferRules.withinDaemonLimits(CardTextMetrics.line(201)), "201 scalars")
        XCTAssertTrue(CommandOfferRules.withinDaemonLimits(Fx.lines(5) + "\n" + CardTextMetrics.line(200)), "the long line is the sixth")
        XCTAssertFalse(CommandOfferRules.withinDaemonLimits("a\n" + CardTextMetrics.line(201)), "any one line over 200")
        XCTAssertTrue(CommandOfferRules.withinDaemonLimits(String(repeating: "e\u{0301}", count: 100)), "200 scalars in 100 characters")
        XCTAssertFalse(CommandOfferRules.withinDaemonLimits(String(repeating: "e\u{0301}", count: 101)),
                       "202 scalars in 101 characters: scalars are counted, not characters")
    }

    func testM2_6_rules_fitsWidthIsWhetherEveryLineFitsOnOneLineInTheFont() {
        let font = CommandOfferCardView.commandFont
        let attributes: [NSAttributedString.Key: Any] = [.font: font, .ligature: 0]
        let line = CardTextMetrics.line(40)
        let exact = ceil(NSAttributedString(string: line, attributes: attributes).size().width)

        XCTAssertTrue(CommandOfferRules.fitsWidth(line, font: font, width: exact), "exactly as wide as the line")
        XCTAssertFalse(CommandOfferRules.fitsWidth(line, font: font, width: exact - 2), "a little narrower: it would wrap")
        XCTAssertTrue(CommandOfferRules.fitsWidth("ab\n\(line)\ncd", font: font, width: exact), "the widest line decides")
        XCTAssertFalse(CommandOfferRules.fitsWidth("ab\n\(line)\(line)\ncd", font: font, width: exact), "one wide line disqualifies the rest")
        XCTAssertFalse(CommandOfferRules.fitsWidth("a", font: font, width: 0), "no width, no fit")
    }

    func testM2_6_rules_runNowVerdictAllowsOnlyWhatIsVisibleInFull() {
        let font = CommandOfferCardView.commandFont
        let wide: CGFloat = 4000

        XCTAssertTrue(CommandOfferRules.runNowVerdict(command: "git status", font: font, width: wide).isAllowed)
        XCTAssertTrue(CommandOfferRules.runNowVerdict(command: Fx.lines(6), font: font, width: wide).isAllowed)
        for (name, command, width) in [("7 lines", Fx.lines(7), wide), ("a hidden character", "a\u{202E}b", wide),
                                       ("a 201-scalar line", CardTextMetrics.line(201), wide),
                                       ("a line wider than the card", CardTextMetrics.line(200), 100),
                                       ("a card not laid out yet", "git status", 0)] as [(String, String, CGFloat)] {
            let verdict = CommandOfferRules.runNowVerdict(command: command, font: font, width: width)
            XCTAssertFalse(verdict.isAllowed, name)
            if case .needsReview(let reason) = verdict {
                XCTAssertTrue(reason.hasPrefix("Review first"), "\(name): \(reason)")
            }
        }
    }

    func testM2_6_rules_sha256IsTheLowercaseHexOfTheUTF8Bytes() {
        XCTAssertEqual(CommandOfferRules.sha256Hex("git status"),
                       "e62b04aadf39df1a47b771265e4ae5c452df3f1903d5c263ab00f088e86102f6")
        XCTAssertEqual(CommandOfferRules.sha256Hex(""),
                       "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        for text in ["git status\n    git log -3", "caf\u{00E9} \u{1F600}", "a\u{202E}b", "e\u{0301}", "\u{00E9}"] {
            XCTAssertEqual(CommandOfferRules.sha256Hex(text), Fx.sha256(text), text.debugDescription)
        }
        XCTAssertNotEqual(CommandOfferRules.sha256Hex("e\u{0301}"), CommandOfferRules.sha256Hex("\u{00E9}"),
                          "canonically equal text is different bytes, and a different hash")
    }

    // MARK: M2-6 Rules, on a card

    private var notVisibleInFull: [(name: String, command: String, width: CGFloat)] {
        [
            ("7 lines", Fx.lines(7), 520),
            ("a line of 201 scalars (on a card wide enough to show it)", CardTextMetrics.line(201), CardTextMetrics.cardWidth(fitting: 260)),
            ("202 scalars in 101 characters (on a card wide enough)", String(repeating: "e\u{0301}", count: 101), CardTextMetrics.cardWidth(fitting: 260)),
            ("a line wider than the card's text (under 200 scalars)", CardTextMetrics.line(100), 520),
            ("a right-to-left override", "echo a\u{202E}b", 520),
            ("a zero-width space", "echo a\u{200B}b", 520),
            ("a tab", "echo a\tb", 520),
            ("a no-break space", "echo a\u{00A0}b", 520),
        ]
    }

    func testM2_6_aCommandNotVisibleInFullIsNotRunByCommandClickAndTheCardSaysWhy() {
        for (name, command, width) in notVisibleInFull {
            let rig = card(command, width: width)
            XCTAssertTrue(rig.card.hasRunControl, "\(name): it can still be reviewed")
            XCTAssertTrue(rig.card.runIcon.toolTip?.contains("Review first") == true,
                          "\(name): the tooltip explains: \(rig.card.runIcon.toolTip ?? "nil")")

            rig.commandClick()

            XCTAssertEqual(rig.sent.anyStartCount, 0, "\(name): ⌘+click sent a start")
            XCTAssertTrue(rig.card.statusText.hasPrefix("Review first"), "\(name): \(rig.card.statusText.debugDescription)")
            XCTAssertTrue(rig.visibleTexts.contains(rig.card.statusText), "\(name): the reason is on screen")
            XCTAssertTrue(rig.sent.refusalReports.isEmpty, "\(name): a person's gesture is not a refusal")
            XCTAssertTrue(rig.log.reviews.isEmpty, "\(name): ⌘+click does not review either")
        }
    }

    func testM2_6_aCommandNotVisibleInFullIsNotRunByControlReturnAndTheCardSaysWhy() {
        for (name, command, width) in notVisibleInFull {
            let rig = card(command, width: width)

            rig.card.keyDown(with: rig.key(36, "\r", [.control]))

            XCTAssertEqual(rig.sent.anyStartCount, 0, "\(name): ⌃Return sent a start")
            XCTAssertTrue(rig.card.statusText.hasPrefix("Review first"), "\(name): \(rig.card.statusText.debugDescription)")
            XCTAssertTrue(rig.sent.refusalReports.isEmpty, name)
        }
    }

    func testM2_6_shiftClickStillReviewsACommandThatIsNotVisibleInFull() {
        for (name, command, width) in notVisibleInFull {
            let rig = card(command, width: width)

            rig.shiftClick()

            XCTAssertEqual(rig.log.reviews.count, 1, name)
            XCTAssertTrue(RunViews.sameBytes(rig.log.reviews.first?.command ?? "", command), "\(name): the raw text")
            XCTAssertEqual(rig.sent.anyStartCount, 0, "\(name): reviewing starts nothing")
        }
    }

    func testM2_6_aCommandVisibleInFullRunsByCommandClickAndByControlReturn() {
        let cases: [(name: String, command: String, width: CGFloat)] = [
            ("one short line", "git status", 520),
            ("indented second line", "git status\n    git log -3", 520),
            ("exactly 6 lines", Fx.lines(6), 520),
            ("exactly 200 scalars on a card that shows them", CardTextMetrics.line(200), CardTextMetrics.cardWidth(fitting: 200)),
            ("200 scalars in 100 characters", String(repeating: "e\u{0301}", count: 100), CardTextMetrics.cardWidth(fitting: 140)),
        ]
        for (name, command, width) in cases {
            let byClick = card(command, width: width)
            byClick.commandClick()
            XCTAssertEqual(byClick.sent.cardOfferStarts.count, 1, "\(name): ⌘+click sends one start")
            XCTAssertEqual(byClick.sent.cardOfferStarts.first?.gesture, .cmdRun, name)
            XCTAssertEqual(byClick.sent.cardOfferStarts.first?.sha256, Fx.sha256(command), name)

            let byKey = card(command, width: width)
            byKey.card.keyDown(with: byKey.key(36, "\r", [.control]))
            XCTAssertEqual(byKey.sent.cardOfferStarts.count, 1, "\(name): ⌃Return sends one start")
            XCTAssertEqual(byKey.sent.cardOfferStarts.first?.gesture, .cmdRun, name)
        }
    }

    func testM2_6_resizingTheCardNarrowerReEvaluatesWhetherTheCommandIsVisibleInFull() {
        let command = CardTextMetrics.line(40)
        let rig = card(command, width: CardTextMetrics.cardWidth(fitting: 60))
        XCTAssertEqual(rig.card.runIcon.toolTip, runTooltip, "wide enough: both gestures")
        XCTAssertTrue(rig.card.currentSnapshot()?.verdict.isAllowed == true)

        rig.setWidth(CardTextMetrics.cardWidth(fitting: 20))
        // The run icon sits at the card's trailing edge, so a resize moves it: it has its first second again.
        rig.advance(CommandOfferStore.renderGuardInterval)

        XCTAssertTrue(rig.card.currentSnapshot()?.verdict.isAllowed == false, "a line that would wrap is not visible in full")
        XCTAssertTrue(rig.card.runIcon.toolTip?.contains("Review first") == true, "\(rig.card.runIcon.toolTip ?? "nil")")
        rig.commandClick()
        XCTAssertEqual(rig.sent.anyStartCount, 0, "⌘+click on the narrow card sends nothing")
        XCTAssertTrue(rig.card.statusText.hasPrefix("Review first"), rig.card.statusText)

        rig.setWidth(CardTextMetrics.cardWidth(fitting: 60))

        XCTAssertTrue(rig.card.currentSnapshot()?.verdict.isAllowed == true, "wide again: allowed again")
        XCTAssertEqual(rig.card.runIcon.toolTip, runTooltip)
        // The run icon sits at the card's trailing edge, so the resize moved it: it has its first second again.
        rig.commandClick()
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 0, "the icon moved a moment ago: not yet")
        rig.advance(CommandOfferStore.renderGuardInterval)
        rig.commandClick()
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "and ⌘+click runs it")
    }

    // MARK: M2-10 States

    private func assertCopyOnly(_ rig: OfferCardRig, _ name: String, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertFalse(rig.card.hasRunControl, "\(name): no run control", file: file, line: line)
        XCTAssertFalse(RunViews.isVisible(rig.card.runIcon), "\(name): the icon is not drawn", file: file, line: line)

        rig.commandClick()
        rig.shiftClick()
        rig.card.keyDown(with: rig.key(36, "\r", [.control]))
        rig.card.keyDown(with: rig.key(36, "\r"))
        rig.card.keyDown(with: rig.key(49, " "))
        XCTAssertFalse(rig.card.accessibilityPerformPress(), "\(name): no default action", file: file, line: line)
        XCTAssertTrue((rig.card.accessibilityCustomActions() ?? []).isEmpty, "\(name): no Run now", file: file, line: line)
        rig.assertNothingHappened("for \(name)", file: file, line: line)

        XCTAssertTrue(RunViews.isVisible(rig.card.copyButton), "\(name): copy is there", file: file, line: line)
        rig.card.copyButton.performClick(nil)
        XCTAssertEqual(rig.log.copies.count, 1, name, file: file, line: line)
        XCTAssertTrue(RunViews.sameBytes(rig.log.copies.first ?? "", Fx.command), "\(name): copy works", file: file, line: line)
    }

    func testM2_10_anOfferThatCanNoLongerRunSaysWhyAndHasNoRunControl() {
        let cases: [(state: CommandOfferState, label: String)] = [
            (.expiredSession, "Expired: session ended"), (.expired, "Expired"), (.replaced, "Replaced"),
            (.notRunnableHere, "Not runnable here"),
        ]
        for (state, label) in cases {
            let rig = makeOfferCard(offers: [Fx.offer(state: state)])

            XCTAssertEqual(rig.card.stateLabelText, label)
            XCTAssertTrue(rig.visibleTexts.contains(label), "\(label) is on screen: \(rig.visibleTexts)")
            assertCopyOnly(rig, label)
        }
    }

    func testM2_10_aNotRunnableHereOfferPointsAtRunCommand() {
        let rig = makeOfferCard(offers: [Fx.offer(state: .notRunnableHere)])

        XCTAssertNotNil(rig.card.hintText)
        XCTAssertTrue(rig.card.hintText?.contains("Run Command") == true, rig.card.hintText ?? "nil")
        XCTAssertTrue(rig.visibleTexts.contains { $0.contains("Run Command") }, "the hint is on screen")
    }

    func testM2_10_aDisabledOrUnknownStateShowsNoRunControlAndNoLabelAndCopyWorks() {
        for state in [CommandOfferState.disabled, .unknown("a_state_from_the_future")] {
            let rig = makeOfferCard(offers: [Fx.offer(state: state)])

            XCTAssertNil(rig.card.stateLabelText, "\(state)")
            assertCopyOnly(rig, "\(state)")
        }
    }

    func testM2_10_theLabelChangesWhenANewFrameReplacesTheOffer() {
        let rig = makeOfferCard()
        XCTAssertNil(rig.card.stateLabelText)
        XCTAssertTrue(rig.card.hasRunControl)

        rig.ingest([Fx.offer(state: .expired)])
        XCTAssertEqual(rig.card.stateLabelText, "Expired")
        XCTAssertFalse(rig.card.hasRunControl)

        rig.ingest([Fx.offer(state: .replaced)])
        XCTAssertEqual(rig.card.stateLabelText, "Replaced")
        XCTAssertTrue(rig.visibleTexts.contains("Replaced"))
        XCTAssertFalse(rig.visibleTexts.contains("Expired"), "the old label is gone")

        rig.ingest([Fx.offer(state: .live)])
        XCTAssertNil(rig.card.stateLabelText)
        XCTAssertTrue(rig.card.hasRunControl, "a live offer is runnable again")
    }

    func testM2_10_aFrameForTheFocusThatDropsTheOfferLeavesACopyOnlyCard() {
        let rig = makeOfferCard()

        rig.ingest([])

        XCTAssertFalse(rig.card.hasRunControl)
        rig.card.copyButton.performClick(nil)
        XCTAssertEqual(rig.log.copies.count, 1)
    }

    // MARK: M2-11 The switch and the connection, card side

    func testM2_11_withTheSwitchOffTheCardHasNoRunControlAndNoLabelAndCopyStillWorks() {
        let rig = makeOfferCard()
        XCTAssertTrue(rig.card.hasRunControl, "harness")

        rig.offers.setEnabled(false)

        XCTAssertFalse(rig.card.hasRunControl)
        XCTAssertFalse(RunViews.isVisible(rig.card.runIcon))
        XCTAssertNil(rig.card.stateLabelText, "a live offer with the switch off says nothing")
        XCTAssertFalse(rig.visibleTexts.contains { $0 == "Expired" || $0 == "Replaced" || $0 == "Not runnable here" })
        rig.commandClick()
        rig.shiftClick()
        rig.assertNothingHappened("with the switch off")
        rig.card.copyButton.performClick(nil)
        XCTAssertTrue(RunViews.sameBytes(rig.log.copies.first ?? "", Fx.command))
    }

    func testM2_11_switchingBackOnRestoresTheRunControl() {
        let rig = makeOfferCard()
        rig.offers.setEnabled(false)
        XCTAssertFalse(rig.card.hasRunControl, "harness")

        rig.offers.setEnabled(true)

        XCTAssertTrue(rig.card.hasRunControl)
        XCTAssertTrue(RunViews.isVisible(rig.card.runIcon))
        XCTAssertNil(rig.card.stateLabelText)
    }

    func testM2_11_theSwitchOffTakesTheRunControlFromEveryCardOfTheFocus() {
        let first = makeOfferCard(offers: [Fx.offer(), Fx.offer(id: "offer-2", toolUseId: "toolu_2")])
        let second = makeOfferCard(offers: [Fx.offer(), Fx.offer(id: "offer-2", toolUseId: "toolu_2")],
                                   call: Fx.call(toolUseId: "toolu_2"), sharing: first)
        XCTAssertTrue(first.card.hasRunControl && second.card.hasRunControl, "harness")

        first.offers.setEnabled(false)

        XCTAssertFalse(first.card.hasRunControl)
        XCTAssertFalse(second.card.hasRunControl)
    }

    func testAConnectionThatDropsTakesTheRunControlAndTheOfferAndReturnsWithTheDaemonsResend() {
        let rig = makeOfferCard()

        rig.offers.connectionChanged(false)
        XCTAssertFalse(rig.card.hasRunControl, "offers are forgotten with the connection")
        rig.card.copyButton.performClick(nil)
        XCTAssertEqual(rig.log.copies.count, 1, "copy still works")

        rig.offers.connectionChanged(true)
        XCTAssertFalse(rig.card.hasRunControl, "until the daemon sends the list again")
        rig.ingest([Fx.offer()])
        XCTAssertTrue(rig.card.hasRunControl)
    }

    // MARK: Drawn in the order written, whatever letters the command holds

    private let rightToLeftCommands: [(name: String, command: String)] = [
        ("Hebrew at both ends", "\u{05D0}bc echo \u{05EA}"),
        ("Arabic at both ends", "\u{0627}abc \u{0645}"),
        ("Hebrew on a later line", "echo ok\n\u{05D0}bc \u{05EA}"),
    ]

    func testTheCommandIsDrawnLeftToRightWhateverLettersItHolds() throws {
        for (name, command) in rightToLeftCommands {
            let rig = card(command)
            let field = try XCTUnwrap(RunViews.label("command-offer-command", in: rig.card), name)

            XCTAssertEqual(field.attributedStringValue.string, command, "\(name): the text itself is not changed")
            assertDrawnLeftToRight(field.attributedStringValue, name)
        }
    }

    func testWithoutTheOverrideTheTextSystemWouldDrawTheFirstHebrewLetterAtTheRight() {
        // The check above sees reordering: the same text, with nothing forcing its direction, is drawn reversed.
        let command = "\u{05D0}bc echo \u{05EA}"
        let plain = NSAttributedString(string: command, attributes: [.font: CommandOfferCardView.commandFont])

        XCTAssertFalse(DrawnText.isDrawnLeftToRight(plain), "harness: a plain Hebrew-first line is reordered")
        XCTAssertGreaterThan(DrawnText.x(ofCharacterAt: 0, in: plain),
                             DrawnText.x(ofCharacterAt: (command as NSString).length - 1, in: plain), "harness")
    }

    func testTheFirstLetterOfAHebrewCommandIsTheLeftMostThingDrawn() throws {
        let command = "\u{05D0}bc echo \u{05EA}"
        let rig = card(command)
        let field = try XCTUnwrap(RunViews.label("command-offer-command", in: rig.card))
        let drawn = field.attributedStringValue
        let last = (command as NSString).length - 1

        XCTAssertLessThan(DrawnText.x(ofCharacterAt: 0, in: drawn), DrawnText.x(ofCharacterAt: 1, in: drawn))
        XCTAssertLessThan(DrawnText.x(ofCharacterAt: 0, in: drawn), DrawnText.x(ofCharacterAt: last, in: drawn),
                          "the letter written first is drawn left of the one written last")
    }

    func testM2_6_rules_theCardMeasuresACommandWithTheAttributesItDrawsWith() {
        let font = CommandOfferCardView.commandFont
        let attributes = CommandOfferRules.drawnAttributes(font: font)

        XCTAssertEqual(attributes[.font] as? NSFont, font)
        XCTAssertEqual(attributes[.ligature] as? Int, 0)
        XCTAssertEqual((attributes[.paragraphStyle] as? NSParagraphStyle)?.baseWritingDirection, .leftToRight)
        let override = NSNumber(value: NSWritingDirection.leftToRight.rawValue | (1 << 1))
        XCTAssertEqual(attributes[.writingDirection] as? [NSNumber], [override])
        for (name, command) in rightToLeftCommands {
            let first = String(CommandOfferRules.lines(of: command)[0])
            let exact = ceil(NSAttributedString(string: first, attributes: attributes).size().width)

            XCTAssertTrue(CommandOfferRules.fitsWidth(command, font: font, width: exact + 400), "\(name): fits when wide")
            XCTAssertTrue(CommandOfferRules.fitsWidth(first, font: font, width: exact), "\(name): exactly as wide as drawn")
            XCTAssertFalse(CommandOfferRules.fitsWidth(first, font: font, width: exact - 2), "\(name): a little narrower wraps")
        }
    }

    // MARK: M2-6 Wholly on screen: ⌘+click and ⌃Return run only a command whose every line is in view

    /// A card in a scroll view of height `viewport`, settled where it is (past its first second).
    private func scrolledCard(_ command: String = Fx.lines(6), voiceOver: Bool = false,
                              viewport: (OfferCardRig) -> CGFloat) -> OfferCardRig {
        let rig = makeOfferCard(offers: [Fx.offer(command: command)], call: Fx.call(command: command),
                                voiceOver: voiceOver, settle: false,
                                scroll: OfferCardScroll(viewport: 800, documentHeight: 2000, cardTop: 20))
        rig.setViewportHeight(viewport(rig))
        rig.advance(CommandOfferStore.renderGuardInterval)
        return rig
    }

    /// Only the first sliver of the command shows under the run icon; the rest is below the fold.
    private func halfClippedCard(voiceOver: Bool = false) -> OfferCardRig {
        scrolledCard(voiceOver: voiceOver) { $0.iconFrameInDocument.maxY + 6 }
    }

    /// Only the top of the run icon shows: the icon is in view, the whole command is not.
    private func commandOutOfViewCard(voiceOver: Bool = false) -> OfferCardRig {
        scrolledCard(voiceOver: voiceOver) { $0.iconFrameInDocument.minY + 6 }
    }

    func testM2_6_aCommandCutOffByTheScrollViewIsNotRunByCommandClickAndTheCardSaysToScrollIt() {
        let rig = halfClippedCard()
        XCTAssertTrue(rig.card.hasRunControl, "harness")
        XCTAssertLessThan(rig.scrollView!.contentView.bounds.height, rig.cardFrameInDocument.maxY, "harness: lines are cut off")

        rig.commandClick()

        XCTAssertEqual(rig.sent.anyStartCount, 0, "a command with lines below the fold is not run: \(rig.sent.frames)")
        XCTAssertEqual(rig.card.statusText, CommandOfferRules.scrollIntoViewReason)
        XCTAssertEqual(CommandOfferRules.scrollIntoViewReason,
                       "Scroll the whole command into view to run it, or Shift+click to review.")
        XCTAssertTrue(rig.visibleTexts.contains(CommandOfferRules.scrollIntoViewReason), "on screen: \(rig.visibleTexts)")
        XCTAssertTrue(rig.sent.refusalReports.isEmpty, "this is the card's own rule, not a refused gesture")
        XCTAssertTrue(rig.log.reviews.isEmpty)
    }

    func testM2_6_aCommandCutOffByTheScrollViewIsNotRunByControlReturnEither() {
        let rig = halfClippedCard()

        rig.card.keyDown(with: rig.key(36, "\r", [.control]))

        XCTAssertEqual(rig.sent.anyStartCount, 0, "\(rig.sent.frames)")
        XCTAssertEqual(rig.card.statusText, CommandOfferRules.scrollIntoViewReason)
    }

    func testM2_6_aCommandWhollyOutOfViewWithTheRunIconInViewIsNotRunEither() {
        let rig = commandOutOfViewCard()
        XCTAssertTrue(rig.card.hasRunControl, "harness")

        rig.commandClick()
        rig.card.keyDown(with: rig.key(36, "\r", [.control]))

        XCTAssertEqual(rig.sent.anyStartCount, 0, "\(rig.sent.frames)")
        XCTAssertEqual(rig.card.statusText, CommandOfferRules.scrollIntoViewReason)
    }

    func testM2_6_shiftClickAndTheKeysStillReviewACommandCutOffByTheScrollView() {
        let rig = halfClippedCard()

        rig.shiftClick()
        XCTAssertEqual(rig.log.reviews.count, 1, "Shift+click reviews")
        rig.card.keyDown(with: rig.key(36, "\r"))
        XCTAssertEqual(rig.log.reviews.count, 2, "Return reviews")
        rig.card.keyDown(with: rig.key(49, " "))
        XCTAssertEqual(rig.log.reviews.count, 3, "Space reviews")
        XCTAssertTrue(RunViews.sameBytes(rig.log.reviews.last?.command ?? "", Fx.lines(6)), "the whole text goes to the review")
        XCTAssertEqual(rig.sent.anyStartCount, 0)
    }

    func testM2_6_theMenusReviewAndRunStillOpensTheReviewForACommandCutOffByTheScrollView() {
        let rig = halfClippedCard()
        guard let item = rig.card.makeMenu()?.items.first(where: { $0.title == "Review and Run\u{2026}" }),
              let action = item.action else { return XCTFail("no menu item") }
        makeCurrent(rig.mouse(.leftMouseUp))

        _ = NSApp.sendAction(action, to: item.target, from: item)

        XCTAssertEqual(rig.log.reviews.count, 1)
        XCTAssertEqual(rig.sent.anyStartCount, 0)
    }

    func testM2_6_scrollingTheWholeCommandIntoViewMakesCommandClickAndControlReturnRunIt() {
        let rig = halfClippedCard()
        rig.commandClick()
        XCTAssertEqual(rig.sent.anyStartCount, 0, "harness: refused while cut off")
        XCTAssertEqual(rig.card.statusText, CommandOfferRules.scrollIntoViewReason, "harness")

        rig.setViewportHeight(rig.cardFrameInDocument.maxY + 20)
        rig.commandClick()
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "\u{2318}+click runs once the whole command shows")
        XCTAssertEqual(rig.card.statusText, "", "and the reason is gone")

        rig.releasePendingStart()   // the card refuses a second start while the first waits
        rig.card.keyDown(with: rig.key(36, "\r", [.control]))
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 2, "\u{2303}Return runs too")
        XCTAssertEqual(rig.sent.cardOfferStarts.last?.gesture, .cmdRun)
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    func testM2_6_aCommandWhollyInAScrollViewRunsByCommandClickAndControlReturn() {
        let rig = scrolledCard { $0.cardFrameInDocument.maxY + 40 }

        rig.commandClick()
        rig.releasePendingStart()   // the card refuses a second start while the first waits
        rig.card.keyDown(with: rig.key(36, "\r", [.control]))

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 2, "\(rig.sent.frames)")
        XCTAssertEqual(rig.card.statusText, "")
    }

    func testM2_6_aCardTabbedToWithNoneOfItInViewDoesNotRunByControlReturn() {
        let rig = makeOfferCard(settle: false,
                                scroll: OfferCardScroll(viewport: 300, documentHeight: 3000, cardTop: 1500))
        XCTAssertTrue(rig.window.makeFirstResponder(rig.card), "harness: the card has the keyboard")
        rig.advance(30)

        rig.card.keyDown(with: rig.key(36, "\r", [.control]))

        XCTAssertEqual(rig.sent.anyStartCount, 0, "\(rig.sent.frames)")
    }

    func testM2_6_aCardPartlyBelowTheWindowEdgeIsNotRunByCommandClick() {
        // No scroll view: the window itself clips the card (a short window, the card at its bottom edge).
        let rig = makeOfferCard(offers: [Fx.offer(command: Fx.lines(6))], call: Fx.call(command: Fx.lines(6)),
                                settle: false)
        rig.window.setContentSize(NSSize(width: 700, height: 80))
        rig.relayout()
        rig.advance(CommandOfferStore.renderGuardInterval)
        XCTAssertLessThan(rig.window.contentView!.bounds.height, rig.card.frame.height + 10, "harness: the card is cut by the window")

        rig.commandClick()

        XCTAssertEqual(rig.sent.anyStartCount, 0, "\(rig.sent.frames)")
    }
}
