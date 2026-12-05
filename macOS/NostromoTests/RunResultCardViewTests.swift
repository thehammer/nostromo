import XCTest
import AppKit

// The result card of a Run Command run, in the conversation: the operator's own run, never sent to the session.
//
// Contract in brief:
//   * Collapsed it is one line: the command's first line, how it ended (`exit 0`, `exit 2`, `stopped`,
//     `timed out`, `could not start`) with how long it took, or "Running" with Stop.
//   * Expanded it also shows the whole command, the directory, who ran it, the output (the head, a note of
//     how many lines were left out, the tail), and Copy command / Copy output copy exactly what is shown.
//   * Stop acts only for a person (the same gate as the sheet's): a synthetic click, a stale event and an
//     Accessibility press with VoiceOver off do nothing and are reported once; the QA instance is let through.
//   * Characters a reader cannot see (bidi controls, zero-width characters) are shown as `<U+XXXX>`.
//   * A run the daemon could not send whole is a note naming its run id, never silently nothing.
//   * A turn that has cards shows them after its blocks, and is taller for them (and taller again expanded).
//   * What app-control reads off a card never carries the command: the card's label says only how the run went.

final class RunResultCardViewTests: RunCommandTestCase {

    private let canaryCommand = "echo SECRET-COMMAND-7f3a"
    private let canaryDirectory = "/secret/dir-7f3a"
    private let canaryOutput = "SECRET-OUTPUT-7f3a\n"

    private func texts(_ card: RunResultCardView) -> [String] { RunViews.visibleTexts(in: card) }

    private func outputView(_ card: RunResultCardView) -> RunOutputView? { RunViews.first(RunOutputView.self, in: card) }

    // MARK: Collapsed

    func testACollapsedCardShowsTheFirstLineOfTheCommandOnly() {
        let rig = RunStoreRig()
        let (card, _) = makeCard(rig, record: RunStoreRig.record(script: "echo one\necho two\necho three"), expanded: false)

        let shown = texts(card)

        XCTAssertTrue(shown.contains { $0.contains("echo one") }, "\(shown)")
        XCTAssertFalse(shown.contains { $0.contains("echo two") }, "only the first line is shown: \(shown)")
    }

    func testACollapsedCardSaysHowTheRunEnded() {
        let cases: [(RunOutcome, String)] = [(.exit(code: 0), "exit 0"), (.exit(code: 2), "exit 2"), (.stopped, "stopped"),
                                             (.timedOut, "timed out"), (.couldNotStart, "could not start"),
                                             (.unknown("something_new"), "ended")]
        for (outcome, text) in cases {
            let rig = RunStoreRig()
            let record = RunStoreRig.record(status: .finished(outcome, durationMs: 1500))
            let (card, _) = makeCard(rig, record: record, expanded: false)

            let shown = texts(card)

            XCTAssertTrue(shown.contains { $0.contains(text) }, "\(text): \(shown)")
            XCTAssertFalse(shown.contains { $0.contains("Running") }, "\(text): a finished run is not running")
            XCTAssertFalse(RunViews.isVisible(card.stopButton), "\(text): nothing left to stop")
        }
    }

    func testAFinishedCardShowsHowLongTheRunTook() {
        let rig = RunStoreRig()
        let (card, _) = makeCard(rig, record: RunStoreRig.record(status: .finished(.exit(code: 0), durationMs: 1500)), expanded: false)
        XCTAssertTrue(texts(card).contains { $0.contains("exit 0") && $0.contains("1.5 s") }, "\(texts(card))")
    }

    func testDurationsReadInMillisecondsSecondsAndMinutes() {
        XCTAssertEqual(RunResultCardView.durationText(milliseconds: 250), "250 ms")
        XCTAssertEqual(RunResultCardView.durationText(milliseconds: 1500), "1.5 s")
        XCTAssertEqual(RunResultCardView.durationText(milliseconds: 61_000), "1 m 01 s")
    }

    func testARunningCardSaysRunningAndOffersStop() {
        let rig = RunStoreRig()
        let (card, _) = makeCard(rig, record: RunStoreRig.record(status: .running), expanded: false)

        XCTAssertTrue(texts(card).contains { $0.contains("Running") }, "\(texts(card))")
        XCTAssertTrue(RunViews.isVisible(card.stopButton))
    }

    func testACardThatFinishesSwapsRunningForTheOutcomeAndHidesStop() {
        let rig = RunStoreRig()
        let running = RunStoreRig.record(status: .running)
        let (card, _) = makeCard(rig, record: running, expanded: false)
        var done = running
        done.status = .finished(.exit(code: 2), durationMs: 800)

        card.update(record: done, expanded: false)

        XCTAssertTrue(texts(card).contains { $0.contains("exit 2") }, "\(texts(card))")
        XCTAssertFalse(texts(card).contains { $0.contains("Running") })
        XCTAssertFalse(RunViews.isVisible(card.stopButton))
    }

    func testTheOutputIsNotShownWhileTheCardIsCollapsed() {
        let rig = RunStoreRig()
        let output = RunOutput(head: "hello\n", tail: "", omittedLines: 0)
        let (card, _) = makeCard(rig, record: RunStoreRig.record(output: output), expanded: false)

        XCTAssertFalse(outputView(card).map(RunViews.isVisible) ?? false)
        XCTAssertFalse(RunViews.isVisible(card.copyCommandButton))
    }

    func testTheToggleAsksTheStoreToExpandAndCollapseTheCard() {
        let rig = RunStoreRig()
        let (card, _) = makeCard(rig, record: RunStoreRig.record("run-1"), expanded: false)

        card.toggleButton.performClick(nil)
        XCTAssertTrue(rig.store.isExpanded("run-1"))

        card.toggleButton.performClick(nil)
        XCTAssertFalse(rig.store.isExpanded("run-1"))
    }

    // MARK: Expanded

    func testAnExpandedCardShowsTheWholeCommandTheDirectoryAndWhoRanIt() {
        let rig = RunStoreRig()
        let script = "set -e\n\tmake test\necho 'done'\n"
        let (card, _) = makeCard(rig, record: RunStoreRig.record(script: script, cwd: "/Users/dev/billing"), expanded: true)

        let shown = texts(card)

        XCTAssertTrue(shown.contains { RunViews.sameBytes($0, script) }, "the whole command, as typed: \(shown)")
        XCTAssertTrue(shown.contains { $0.contains("/Users/dev/billing") }, "the directory: \(shown)")
        XCTAssertTrue(shown.contains { $0.contains("You") }, "who ran it: \(shown)")
        XCTAssertTrue(RunViews.isVisible(card.copyCommandButton))
        XCTAssertTrue(RunViews.isVisible(card.copyOutputButton))
    }

    func testACommandOfferedByAnAgentSaysSo() {
        let rig = RunStoreRig()
        let record = RunStoreRig.record(source: .offered(agent: "Archie", focus: "Billing"))
        let (card, _) = makeCard(rig, record: record, expanded: true)
        XCTAssertTrue(texts(card).contains { $0.contains("Offered by Archie in Billing") }, "\(texts(card))")
    }

    func testAnExpandedCardShowsTheOutputHeadTheOmittedLinesNoteAndTheTail() throws {
        let rig = RunStoreRig()
        let output = RunOutput(head: "first\nsecond\n", tail: "penultimate\nlast\n", omittedLines: 97)
        let (card, _) = makeCard(rig, record: RunStoreRig.record(output: output), expanded: true)

        let shown = try XCTUnwrap(outputView(card)).text

        XCTAssertTrue(shown.hasPrefix("first\nsecond\n"), shown)
        XCTAssertTrue(shown.hasSuffix("penultimate\nlast\n"), shown)
        let note = try XCTUnwrap(shown.range(of: "… 97 lines omitted …"), shown)
        let secondLine = try XCTUnwrap(shown.range(of: "second"), shown)
        let penultimateLine = try XCTUnwrap(shown.range(of: "penultimate"), shown)
        XCTAssertLessThan(secondLine.lowerBound, note.lowerBound, "the note comes after the head")
        XCTAssertLessThan(note.upperBound, penultimateLine.lowerBound, "and before the tail")
        XCTAssertEqual(shown, RunResultCardView.outputText(for: output))
    }

    func testOneOmittedLineIsSingular() {
        let output = RunOutput(head: "a\n", tail: "c\n", omittedLines: 1)
        let text = RunResultCardView.outputText(for: output)
        XCTAssertTrue(text.contains("… 1 line omitted …"), text)
        XCTAssertFalse(text.contains("1 lines"), text)
    }

    func testWithNothingOmittedTheOutputIsTheHeadThenTheTailAndNoNote() {
        let output = RunOutput(head: "all of it\n", tail: "", omittedLines: 0)
        XCTAssertEqual(RunResultCardView.outputText(for: output), "all of it\n")
        XCTAssertFalse(RunResultCardView.outputText(for: RunOutput(head: "a\n", tail: "b\n", omittedLines: 0)).contains("omitted"))
    }

    func testTheOmittedLinesNoteSitsOnALineOfItsOwnEvenWhenTheHeadEndsMidLine() {
        let text = RunResultCardView.outputText(for: RunOutput(head: "partial", tail: "end\n", omittedLines: 3))
        XCTAssertEqual(text, "partial\n… 3 lines omitted …\nend\n")
    }

    func testARunningExpandedCardShowsWhatTheRunHasPrintedSoFar() throws {
        let rig = RunStoreRig()
        rig.store.ingest(.started(rig.runWire("run-1", script: "make test")))
        rig.daemonPrints("run-1", "compiling\n")
        let record = try XCTUnwrap(rig.store.record("run-1"))

        let (card, _) = makeCard(rig, record: record, expanded: true)

        XCTAssertEqual(try XCTUnwrap(outputView(card)).text, "compiling\n")
        XCTAssertTrue(RunViews.isVisible(card.stopButton))
    }

    func testARunTheDaemonCouldNotSendWholeIsMarkedIncomplete() throws {
        let rig = RunStoreRig()
        rig.store.ingest(.started(rig.runWire("run-1")))
        rig.store.ingest(.runError(runId: "run-1", code: "frame_too_large"))
        let record = try XCTUnwrap(rig.store.record("run-1"))
        XCTAssertTrue(record.outputIncomplete, "harness: the store marked it")

        let (card, _) = makeCard(rig, record: record, expanded: true)

        XCTAssertTrue(texts(card).contains { $0.lowercased().contains("could not be loaded") }, "\(texts(card))")
    }

    // MARK: Copy

    func testCopyCommandCopiesTheExactScript() {
        let rig = RunStoreRig()
        var copied: [String] = []
        let script = "echo 'a\tb' \"c\"\n\tindented\ncafé\n"
        let (card, _) = makeCard(rig, record: RunStoreRig.record(script: script), expanded: true, copy: { copied.append($0) })

        card.copyCommandButton.performClick(nil)

        XCTAssertEqual(copied.count, 1)
        XCTAssertTrue(RunViews.sameBytes(copied.first ?? "", script))
    }

    func testCopyOutputCopiesTheOutputAsShown() throws {
        let rig = RunStoreRig()
        var copied: [String] = []
        let output = RunOutput(head: "first\n", tail: "last\n", omittedLines: 40)
        let (card, _) = makeCard(rig, record: RunStoreRig.record(output: output), expanded: true, copy: { copied.append($0) })

        card.copyOutputButton.performClick(nil)

        let shownOutput = try XCTUnwrap(outputView(card)).text
        XCTAssertEqual(copied, [shownOutput], "what is copied is what is shown")
        XCTAssertEqual(copied, ["first\n… 40 lines omitted …\nlast\n"])
    }

    func testCopyOutputOfARunningCardCopiesWhatItHasPrintedSoFar() throws {
        let rig = RunStoreRig()
        var copied: [String] = []
        rig.store.ingest(.started(rig.runWire("run-1")))
        rig.daemonPrints("run-1", "so far\n")
        let (card, _) = makeCard(rig, record: try XCTUnwrap(rig.store.record("run-1")), expanded: true,
                                 copy: { copied.append($0) })

        card.copyOutputButton.performClick(nil)

        XCTAssertEqual(copied, ["so far\n"])
    }

    // MARK: Invisible characters

    func testCharactersAReaderCannotSeeAreMadeVisible() {
        XCTAssertEqual(RunResultCardView.visible("echo \u{202E}evil"), "echo ‹U+202E›evil")
        XCTAssertEqual(RunResultCardView.visible("a\u{200B}b"), "a‹U+200B›b")
        XCTAssertEqual(RunResultCardView.visible("a\u{2066}b\u{2069}"), "a‹U+2066›b‹U+2069›")
        XCTAssertEqual(RunResultCardView.visible("\u{FEFF}x"), "‹U+FEFF›x")
        XCTAssertEqual(RunResultCardView.visible("tag\u{E0041}"), "tag‹U+E0041›")
    }

    func testOrdinaryTextIsShownAsTypedTabsQuotesAndAccentsIncluded() {
        let text = "echo \"it's\"\t$HOME `x` café 日本語 😀\n"
        XCTAssertTrue(RunViews.sameBytes(RunResultCardView.visible(text), text))
    }

    func testACardNeverShowsABidiOverrideInTheCommandOrTheDirectory() {
        let rig = RunStoreRig()
        let record = RunStoreRig.record(script: "echo \u{202E}txet\u{202C}", cwd: "/tmp/\u{200B}proj")
        for expanded in [false, true] {
            let (card, _) = makeCard(rig, record: record, expanded: expanded)
            let shown = texts(card)
            XCTAssertFalse(shown.contains { $0.unicodeScalars.contains { $0.value == 0x202E || $0.value == 0x200B } },
                           "expanded \(expanded): a hidden character is on screen: \(shown)")
            XCTAssertTrue(shown.contains { $0.contains("‹U+202E›") }, "expanded \(expanded): \(shown)")
        }
        let (expandedCard, _) = makeCard(rig, record: record, expanded: true)
        XCTAssertTrue(texts(expandedCard).contains { $0.contains("‹U+200B›") }, "\(texts(expandedCard))")
    }

    func testTheFirstLineOfACommandIsTheTextBeforeTheFirstNewline() {
        XCTAssertEqual(RunResultCardView.firstLine(of: "echo one\necho two"), "echo one")
        XCTAssertEqual(RunResultCardView.firstLine(of: "single"), "single")
    }

    // MARK: Stop answers only a person

    // These hand `performStop` an event (or none, for an Accessibility press) directly: they pin the gate's
    // verdict per kind of input. Stop on the real button, with a person's event left current, is pinned in
    // "Stop on the real button" below.

    private func runningRecord(_ rig: RunStoreRig, runId: String = "run-1") throws -> RunRecord {
        rig.store.ingest(.started(rig.runWire(runId)))
        return try XCTUnwrap(rig.store.record(runId))
    }

    func testAPersonsStopSendsExactlyOneStopForThatRun() throws {
        let rig = RunStoreRig()
        let (card, window) = makeCard(rig, record: try runningRecord(rig, runId: "run-9"), expanded: false)

        card.performStop(event: RunEvents.human(in: window))

        XCTAssertEqual(rig.sent.stops, ["run-9"])
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    func testStopDoesNothingForAnEventAppControlStampedAndReportsItOnce() throws {
        let rig = RunStoreRig()
        let (card, window) = makeCard(rig, record: try runningRecord(rig), expanded: false)

        card.performStop(event: try RunEvents.appControl(in: window))

        XCTAssertTrue(rig.sent.stops.isEmpty, "a synthetic Stop must not stop anything")
        XCTAssertEqual(rig.sent.refusalReports, [.stop])
    }

    func testStopDoesNothingForAStaleEventAndReportsItOnce() throws {
        let rig = RunStoreRig()
        let (card, window) = makeCard(rig, record: try runningRecord(rig), expanded: false)

        card.performStop(event: RunEvents.stale(in: window))

        XCTAssertTrue(rig.sent.stops.isEmpty)
        XCTAssertEqual(rig.sent.refusalReports, [.stop])
    }

    func testStopDoesNothingForAnAccessibilityPressWithVoiceOverOffAndReportsItOnce() throws {
        let rig = RunStoreRig()
        let (card, _) = makeCard(rig, record: try runningRecord(rig), expanded: false)

        card.performStop(event: nil)

        XCTAssertTrue(rig.sent.stops.isEmpty)
        XCTAssertEqual(rig.sent.refusalReports, [.stop])
    }

    func testStopWorksForAnAccessibilityPressWhenVoiceOverIsOn() throws {
        let rig = RunStoreRig()
        let (card, _) = makeCard(rig, record: try runningRecord(rig), expanded: false, gate: rig.gate(voiceOver: true))

        card.performStop(event: nil)

        XCTAssertEqual(rig.sent.stops, ["run-1"])
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    func testTheQAInstanceLetsASyntheticStopThrough() throws {
        let rig = RunStoreRig()
        let (card, window) = makeCard(rig, record: try runningRecord(rig), expanded: false,
                                      gate: rig.gate(allowsSynthetic: true))

        card.performStop(event: try RunEvents.appControl(in: window))

        XCTAssertEqual(rig.sent.stops, ["run-1"])
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    func testAFinishedCardHasNothingToStopEvenForAPerson() {
        let rig = RunStoreRig()
        let (card, window) = makeCard(rig, record: RunStoreRig.record(status: .finished(.exit(code: 0), durationMs: 5)),
                                      expanded: false)

        card.performStop(event: RunEvents.human(in: window))

        XCTAssertTrue(rig.sent.frames.isEmpty)
    }

    // MARK: Stop on the real button: only a real mouse or key event on the button is a person's press

    // `NSApp.currentEvent` is the last event the app handled, so an Accessibility press (VoiceOver off) arrives
    // while a person's recent click in the window is still "current". These tests press the card's real Stop
    // button: an Accessibility press after a fresh person's click was made genuinely current (see
    // `pressThroughAccessibility`), a person's click (`whileHandling` standing in for AppKit's `mouseDown`),
    // and code calling `performClick` under a person's event.

    func testAnAccessibilityPressOnACardsStopWithVoiceOverOffDoesNotStopEvenRightAfterAPersonClickedInTheWindow() throws {
        let rig = RunStoreRig()
        let (card, _) = makeCard(rig, record: try runningRecord(rig), expanded: false)

        pressThroughAccessibility(card.stopButton)

        XCTAssertTrue(rig.sent.stops.isEmpty, "an Accessibility press must not stop the run")
        XCTAssertEqual(rig.sent.refusalReports, [.stop])
        XCTAssertTrue(card.stopButton.isEnabled, "Stop is still there")
        XCTAssertTrue(texts(card).contains { $0.contains("Running") }, "\(texts(card))")
    }

    func testAnAccessibilityPressOnACardsStopStopsTheRunWhenVoiceOverIsOn() throws {
        let rig = RunStoreRig()
        let (card, _) = makeCard(rig, record: try runningRecord(rig), expanded: false, gate: rig.gate(voiceOver: true))

        pressThroughAccessibility(card.stopButton)

        XCTAssertEqual(rig.sent.stops, ["run-1"])
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    func testAPersonsClickOnACardsStopStopsTheRunOnce() throws {
        let rig = RunStoreRig()
        let (card, _) = makeCard(rig, record: try runningRecord(rig, runId: "run-9"), expanded: false)

        personClicks(card.stopButton)

        XCTAssertEqual(rig.sent.stops, ["run-9"])
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    func testARefusedAccessibilityPressOnACardsStopDoesNotStopAPersonsNextClickFromWorking() throws {
        let rig = RunStoreRig()
        let (card, _) = makeCard(rig, record: try runningRecord(rig), expanded: false)
        pressThroughAccessibility(card.stopButton)
        XCTAssertTrue(rig.sent.stops.isEmpty, "harness: the press was refused")

        personClicks(card.stopButton)

        XCTAssertEqual(rig.sent.stops, ["run-1"])
    }

    func testAProgrammaticClickOnACardsStopDoesNothingWhateverPersonsEventIsCurrent() throws {
        let rig = RunStoreRig()
        let (card, window) = makeCard(rig, record: try runningRecord(rig), expanded: false)

        programmaticClick(card.stopButton, whileCurrentIs: RunEvents.human(in: window))
        XCTAssertTrue(rig.sent.stops.isEmpty, "under a fresh click")
        XCTAssertEqual(rig.sent.refusalReports, [.stop], "reported once")

        rig.clock.date.addTimeInterval(2)   // past the report rate limit, so a second report would show
        programmaticClick(card.stopButton, whileCurrentIs: RunEvents.stale(in: window))
        XCTAssertTrue(rig.sent.stops.isEmpty, "under an old click")
    }

    func testAnAppControlClickOnACardsStopDoesNothingEvenWithVoiceOverOn() throws {
        let rig = RunStoreRig()
        let (card, window) = makeCard(rig, record: try runningRecord(rig), expanded: false, gate: rig.gate(voiceOver: true))
        let event = try RunEvents.appControl(in: window)

        card.stopButton.whileHandling(event) { card.stopButton.performClick(nil) }

        XCTAssertTrue(rig.sent.stops.isEmpty, "a synthetic Stop must not stop anything")
        XCTAssertEqual(rig.sent.refusalReports, [.stop])
    }

    func testAnAppControlKeyPressOnACardsStopDoesNothingEvenWithVoiceOverOn() throws {
        let rig = RunStoreRig()
        let (card, window) = makeCard(rig, record: try runningRecord(rig), expanded: false, gate: rig.gate(voiceOver: true))
        let event = RunEvents.key(in: window, keyCode: 49, characters: " ", appControl: true)

        card.stopButton.whileHandling(event) { card.stopButton.performClick(nil) }

        XCTAssertTrue(rig.sent.stops.isEmpty)
        XCTAssertEqual(rig.sent.refusalReports, [.stop])
    }

    func testAnAccessibilityPressOnACardsStopWhileAppControlRunsARequestDoesNothingEvenWithVoiceOverOn() throws {
        let rig = RunStoreRig()
        let (card, _) = makeCard(rig, record: try runningRecord(rig), expanded: false, gate: rig.gate(voiceOver: true))
        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }

        pressThroughAccessibility(card.stopButton)

        XCTAssertTrue(rig.sent.stops.isEmpty)
        XCTAssertEqual(rig.sent.refusalReports, [.stop])
    }

    func testAClickThatLooksHumanOnACardsStopWhileAppControlRunsARequestDoesNothing() throws {
        let rig = RunStoreRig()
        let (card, _) = makeCard(rig, record: try runningRecord(rig), expanded: false)
        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }

        personClicks(card.stopButton)

        XCTAssertTrue(rig.sent.stops.isEmpty)
        XCTAssertEqual(rig.sent.refusalReports, [.stop])
    }

    func testTheQAInstanceLetsAnAppControlClickOnACardsStopThrough() throws {
        let rig = RunStoreRig()
        let (card, window) = makeCard(rig, record: try runningRecord(rig), expanded: false,
                                      gate: rig.gate(allowsSynthetic: true))
        let event = try RunEvents.appControl(in: window)

        card.stopButton.whileHandling(event) { card.stopButton.performClick(nil) }

        XCTAssertEqual(rig.sent.stops, ["run-1"])
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    // MARK: What app-control reads off the card

    func testTheCardsOwnLabelNeverCarriesTheCommandTheDirectoryOrTheOutput() throws {
        let rig = RunStoreRig()
        let finished = RunStoreRig.record(script: canaryCommand, cwd: canaryDirectory,
                                          output: RunOutput(head: canaryOutput, tail: "", omittedLines: 0))
        rig.store.ingest(.started(rig.runWire("run-live", script: canaryCommand, cwd: canaryDirectory)))
        rig.daemonPrints("run-live", canaryOutput)
        let running = try XCTUnwrap(rig.store.record("run-live"))

        for record in [finished, running] {
            for expanded in [false, true] {
                let (card, _) = makeCard(rig, record: record, expanded: expanded)
                let label = card.accessibilityLabel() ?? ""
                let value = "\(card.accessibilityValue() ?? "")"
                for secret in ["SECRET-COMMAND-7f3a", "dir-7f3a", "SECRET-OUTPUT-7f3a"] {
                    XCTAssertFalse(label.contains(secret), "label \(label.debugDescription), expanded \(expanded)")
                    XCTAssertFalse(value.contains(secret), "value \(value.debugDescription), expanded \(expanded)")
                }
                XCTAssertFalse(label.isEmpty, "the card still says something (how the run went)")
            }
        }
    }

    // MARK: A run the daemon could not send

    func testAnUnloadedRunIsANoteNamingItsRunId() {
        let note = RunUnloadedNoteView(runId: "run-lost-42")
        XCTAssertTrue(RunViews.visibleTexts(in: note).contains { $0.contains("run-lost-42") }, "\(RunViews.visibleTexts(in: note))")
    }

    // MARK: A stack of cards

    func testAStackShowsOneCardPerRunInOrderAndTheNotesForUnloadedRunsAfterThem() {
        let rig = RunStoreRig()
        let stack = RunCardsStackView(store: rig.store)

        stack.update(entries: [.run(RunStoreRig.record("a", script: "echo a", sequence: 1)),
                               .run(RunStoreRig.record("b", script: "echo b", sequence: 2)),
                               .unloaded(runId: "lost-1")])

        XCTAssertEqual(stack.cardViews.map(\.runId), ["a", "b"])
        let shown = RunViews.visibleTexts(in: stack)
        XCTAssertTrue(shown.contains { $0.contains("lost-1") }, "\(shown)")
        let views = RunViews.all(in: stack)
        let lastCard = views.lastIndex { $0 is RunResultCardView }
        let note = views.firstIndex { $0 is RunUnloadedNoteView }
        XCTAssertNotNil(note)
        XCTAssertLessThan(lastCard ?? Int.max, note ?? Int.min, "the note comes after the cards")
    }

    func testAStackReusesTheCardOfARunItAlreadyShowsAndUpdatesItInPlace() {
        let rig = RunStoreRig()
        let stack = RunCardsStackView(store: rig.store)
        let running = RunStoreRig.record("a", script: "make test", status: .running, sequence: 1)
        stack.update(entries: [.run(running)])
        let card = stack.cardViews.first
        XCTAssertNotNil(card)

        var finished = running
        finished.status = .finished(.exit(code: 3), durationMs: 90)
        stack.update(entries: [.run(finished), .run(RunStoreRig.record("b", sequence: 2))])

        XCTAssertEqual(stack.cardViews.count, 2)
        XCTAssertTrue(stack.cardViews.first === card, "the same card, not a new one")
        XCTAssertTrue(RunViews.visibleTexts(in: card!).contains { $0.contains("exit 3") })
        XCTAssertFalse(RunViews.isVisible(card!.stopButton))
    }

    func testAStackDropsTheCardOfARunThatIsGone() {
        let rig = RunStoreRig()
        let stack = RunCardsStackView(store: rig.store)
        stack.update(entries: [.run(RunStoreRig.record("a", sequence: 1)), .run(RunStoreRig.record("b", sequence: 2))])

        stack.update(entries: [.run(RunStoreRig.record("b", sequence: 2))])

        XCTAssertEqual(stack.cardViews.map(\.runId), ["b"])
        stack.update(entries: [])
        XCTAssertTrue(stack.cardViews.isEmpty)
    }

    func testAStackShowsACardExpandedExactlyWhenTheStoreSaysItIs() {
        let rig = RunStoreRig()
        let stack = RunCardsStackView(store: rig.store)
        let record = RunStoreRig.record("a", script: "line one\nline two", sequence: 1)

        stack.update(entries: [.run(record)])
        XCTAssertFalse(RunViews.visibleTexts(in: stack).contains { $0.contains("line two") })

        rig.store.setExpanded("a", true)
        stack.update(entries: [.run(record)])
        XCTAssertTrue(RunViews.visibleTexts(in: stack).contains { $0.contains("line two") })
    }

    func testTheFallbackStackIsHiddenWithNoCardsAndShownWithSome() {
        let rig = RunStoreRig()
        let host = RunFallbackHostView(store: rig.store)

        host.update(entries: [])
        XCTAssertTrue(host.isHidden)

        host.update(entries: [.run(RunStoreRig.record("a"))])
        XCTAssertFalse(host.isHidden)
        XCTAssertEqual(host.stack.cardViews.map(\.runId), ["a"])

        host.update(entries: [])
        XCTAssertTrue(host.isHidden)
    }

    // MARK: In a turn

    private func turnView() -> ChatTurnView {
        let turn = ChatTurn(userInput: "hi", timestamp: Date(), blocks: [.text("a short reply")], isComplete: true)
        let view = ChatTurnView(turn: turn, contentAvailable: true, interaction: TurnInteractionState())
        view.setIslandWidth(900)
        return view
    }

    /// Cards in a turn read their expanded state from the shared store (a turn has no other).
    private func expandInSharedStore(_ runId: String) {
        RunCommandStore.shared.setExpanded(runId, true)
        addTeardownBlock { RunCommandStore.shared.setExpanded(runId, false) }
    }

    func testATurnShowsTheCardsAnchoredToIt() {
        let view = turnView()
        let a = "turn-card-\(UUID().uuidString)", b = "turn-card-\(UUID().uuidString)"

        view.setRunCards([.run(RunStoreRig.record(a, script: "echo a", sequence: 1)),
                          .run(RunStoreRig.record(b, script: "echo b", sequence: 2))])

        XCTAssertEqual(view.runCardViews.map(\.runId), [a, b])
        XCTAssertTrue(view.runCardViews.allSatisfy { $0.isDescendant(of: view) }, "the cards are part of the turn")
    }

    func testATurnIsTallerForItsCardsAndTallerStillForEachAdded() {
        let view = turnView()
        let bare = view.islandHeight()

        view.setRunCards([.run(RunStoreRig.record("turn-card-\(UUID().uuidString)", sequence: 1))])
        let one = view.islandHeight()
        view.setRunCards([.run(RunStoreRig.record("turn-card-\(UUID().uuidString)", sequence: 1)),
                          .run(RunStoreRig.record("turn-card-\(UUID().uuidString)", sequence: 2))])
        let two = view.islandHeight()

        XCTAssertGreaterThan(one, bare + 10, "a card adds its height to the turn")
        XCTAssertGreaterThan(two, one + 10, "so does a second")
    }

    func testExpandingACardMakesTheTurnTallerAndCollapsingItBringsTheHeightBack() {
        let view = turnView()
        let id = "turn-card-\(UUID().uuidString)"
        let record = RunStoreRig.record(id, script: "echo one\necho two\necho three", cwd: "/Users/dev/billing",
                                        output: RunOutput(head: "one\ntwo\nthree\n", tail: "", omittedLines: 0))
        view.setRunCards([.run(record)])
        let collapsed = view.islandHeight()

        expandInSharedStore(id)
        view.setRunCards([.run(record)])
        let expanded = view.islandHeight()
        RunCommandStore.shared.setExpanded(id, false)
        view.setRunCards([.run(record)])
        let again = view.islandHeight()

        XCTAssertGreaterThan(expanded, collapsed + 20, "the command, directory and output add height")
        XCTAssertEqual(again, collapsed, accuracy: 1)
    }

    func testRemovingTheCardsBringsTheTurnBackToItsOwnHeight() {
        let view = turnView()
        let bare = view.islandHeight()
        view.setRunCards([.run(RunStoreRig.record("turn-card-\(UUID().uuidString)", sequence: 1))])
        XCTAssertGreaterThan(view.islandHeight(), bare)

        view.setRunCards([])

        XCTAssertTrue(view.runCardViews.isEmpty)
        XCTAssertEqual(view.islandHeight(), bare, accuracy: 0.5)
    }

    func testAnUpdateToATurnsCardsKeepsTheCardOfARunItAlreadyShowed() {
        let view = turnView()
        let id = "turn-card-\(UUID().uuidString)"
        let running = RunStoreRig.record(id, status: .running, sequence: 1)
        view.setRunCards([.run(running)])
        let card = view.runCardViews.first
        XCTAssertNotNil(card)

        var done = running
        done.status = .finished(.exit(code: 0), durationMs: 20)
        view.setRunCards([.run(done)])

        XCTAssertTrue(view.runCardViews.first === card)
        XCTAssertTrue(RunViews.visibleTexts(in: card!).contains { $0.contains("exit 0") })
    }

    // MARK: Stopping...

    func testAfterAPersonsStopTheCardSaysStoppingAndStopIsDisabledUntilTheRunFinishes() {
        let rig = RunStoreRig()
        let running = RunStoreRig.record("run-1", status: .running)
        let (card, window) = makeCard(rig, record: running, expanded: false)

        card.performStop(event: RunEvents.human(in: window))

        XCTAssertEqual(card.statusText, "Stopping\u{2026}")
        XCTAssertTrue(texts(card).contains("Stopping\u{2026}"), "\(texts(card))")
        XCTAssertFalse(card.stopButton.isEnabled, "Stop is disabled once pressed")
        XCTAssertEqual(rig.sent.stops, ["run-1"])

        // The store redraws the card while the run is still going: it still says Stopping.
        card.update(record: running, expanded: true)
        XCTAssertEqual(card.statusText, "Stopping\u{2026}")
        XCTAssertFalse(card.stopButton.isEnabled)

        card.performStop(event: RunEvents.human(in: window))
        XCTAssertEqual(rig.sent.stops, ["run-1"], "a second Stop sends no second stop frame")

        var done = running
        done.status = .finished(.stopped, durationMs: 1500)
        card.update(record: done, expanded: true)

        XCTAssertTrue(card.statusText.hasPrefix("stopped"), card.statusText)
        XCTAssertFalse(card.statusText.contains("Stopping"), card.statusText)
        XCTAssertFalse(RunViews.isVisible(card.stopButton), "nothing left to stop")
    }

    // MARK: Streaming output into an expanded card

    /// A run the store knows, still going, with `printed` already on screen.
    private func runningRecord(_ rig: RunStoreRig, _ runId: String = "run-1", printed: String = "") throws -> RunRecord {
        rig.store.ingest(.started(rig.runWire(runId, tag: "focus-1", script: "tail -f app.log")))
        if !printed.isEmpty { rig.daemonPrints(runId, printed) }
        return try XCTUnwrap(rig.store.record(runId))
    }

    func testAnExpandedRunningCardAppendsNewOutputInPlaceAndKeepsTheReadersSelection() throws {
        let rig = RunStoreRig()
        let record = try runningRecord(rig, printed: "alpha\nbeta\n")
        let (card, _) = makeCard(rig, record: record, expanded: true)
        let output = try XCTUnwrap(outputView(card))
        XCTAssertEqual(output.text, "alpha\nbeta\n", "harness: what was printed before the card opened")
        output.textView.setSelectedRange(NSRange(location: 2, length: 3))

        rig.daemonPrints("run-1", "gamma\n")

        XCTAssertEqual(output.text, "alpha\nbeta\ngamma\n", "the new chunk is on screen")
        XCTAssertEqual(output.textView.selectedRange(), NSRange(location: 2, length: 3),
                       "the text was appended, not replaced: the reader's selection stays")
        XCTAssertEqual(card.shownOutput, rig.store.liveText("run-1"))
        XCTAssertEqual(card.shownOutput, "alpha\nbeta\ngamma\n")
    }

    func testAnExpandedRunningCardKeepsAppendingChunkAfterChunk() throws {
        let rig = RunStoreRig()
        let (card, _) = makeCard(rig, record: try runningRecord(rig), expanded: true)
        let output = try XCTUnwrap(outputView(card))

        for chunk in ["one\n", "two\n", "three\n"] { rig.daemonPrints("run-1", chunk) }

        XCTAssertEqual(output.text, "one\ntwo\nthree\n")
        XCTAssertEqual(card.shownOutput, "one\ntwo\nthree\n")
    }

    func testCopyOutputOnAStreamingCardCopiesTheCurrentLiveText() throws {
        let rig = RunStoreRig()
        var copied: [String] = []
        let (card, _) = makeCard(rig, record: try runningRecord(rig), expanded: true, copy: { copied.append($0) })
        XCTAssertFalse(card.copyOutputButton.isEnabled, "harness: nothing to copy yet")

        rig.daemonPrints("run-1", "first\n")
        rig.daemonPrints("run-1", "second\n")
        card.performCopyOutput()

        XCTAssertTrue(card.copyOutputButton.isEnabled, "there is output to copy now")
        XCTAssertEqual(copied, ["first\nsecond\n"])
    }

    func testACollapsedCardIgnoresOutputFramesAndCatchesUpWhenItIsExpanded() throws {
        let rig = RunStoreRig()
        let record = try runningRecord(rig)
        let (card, _) = makeCard(rig, record: record, expanded: false)

        rig.daemonPrints("run-1", "while collapsed\n")

        XCTAssertEqual(card.shownOutput, "", "a collapsed card shows no output")
        XCTAssertEqual(outputView(card)?.text, "", "and holds none")

        card.update(record: try XCTUnwrap(rig.store.record("run-1")), expanded: true)

        XCTAssertEqual(outputView(card)?.text, "while collapsed\n", "expanding shows what the run printed so far")
        XCTAssertEqual(card.shownOutput, "while collapsed\n")
    }

    func testACardIgnoresTheOutputOfAnotherRun() throws {
        let rig = RunStoreRig()
        let record = try runningRecord(rig, "run-1", printed: "mine\n")
        _ = try runningRecord(rig, "run-2")
        let (card, _) = makeCard(rig, record: record, expanded: true)

        rig.daemonPrints("run-2", "not mine\n")

        XCTAssertEqual(outputView(card)?.text, "mine\n")
        XCTAssertEqual(card.shownOutput, "mine\n")
    }

    // MARK: The output is plain text: nothing becomes a link

    private let linkBait = "see https://example.com/x and user@example.com and 555-1234 and www.example.org\n"

    /// `output` holds `linkBait` (or similar) and has been checked and laid out: no `.link` anywhere, no
    /// click handler, nothing that rewrites or detects.
    private func assertPlainOutput(_ output: RunOutputView, _ place: String,
                                   file: StaticString = #filePath, line: UInt = #line) {
        let textView = output.textView
        XCTAssertFalse(output.text.isEmpty, "\(place): harness: there is output", file: file, line: line)
        textView.checkTextInDocument(nil)
        textView.superview?.layoutSubtreeIfNeeded()
        textView.displayIfNeeded()
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))

        var links = 0
        if let storage = textView.textStorage {
            storage.enumerateAttribute(.link, in: NSRange(location: 0, length: storage.length)) { value, _, _ in
                if value != nil { links += 1 }
            }
        }
        XCTAssertEqual(links, 0, "\(place): the output holds \(links) link(s)", file: file, line: line)
        XCTAssertFalse(textView.isAutomaticLinkDetectionEnabled, "\(place): link detection", file: file, line: line)
        XCTAssertFalse(textView.isAutomaticDataDetectionEnabled, "\(place): data detection", file: file, line: line)
        XCTAssertFalse(textView.isRichText, "\(place): rich text", file: file, line: line)
        // AppKit reports detection off for a plain-text view whatever was set, so reading the flag above cannot
        // catch "turned link detection on". Showing the stored setting (rich text on for a moment) does.
        textView.isRichText = true
        XCTAssertFalse(textView.isAutomaticLinkDetectionEnabled, "\(place): link detection is stored on", file: file, line: line)
        XCTAssertFalse(textView.isAutomaticDataDetectionEnabled, "\(place): data detection is stored on", file: file, line: line)
        textView.isRichText = false
        XCTAssertFalse(textView.isEditable, "\(place): editable", file: file, line: line)
        XCTAssertFalse(textView.isAutomaticQuoteSubstitutionEnabled, "\(place): smart quotes", file: file, line: line)
        XCTAssertFalse(textView.isAutomaticTextReplacementEnabled, "\(place): text replacement", file: file, line: line)
        if let delegate = textView.delegate {
            XCTAssertFalse((delegate as AnyObject).responds(to: #selector(NSTextViewDelegate.textView(_:clickedOnLink:at:))),
                           "\(place): a delegate that handles link clicks", file: file, line: line)
        }
    }

    func testAnOutputViewShowsLinkLikeTextAsPlainText() {
        let output = RunOutputView(maxHeight: 240)
        output.setText(linkBait)

        assertPlainOutput(output, "output view")
    }

    func testAFinishedCardsOutputShowsLinkLikeTextAsPlainText() throws {
        let rig = RunStoreRig()
        let record = RunStoreRig.record(output: RunOutput(head: linkBait, tail: "", omittedLines: 0))
        let (card, _) = makeCard(rig, record: record, expanded: true)

        assertPlainOutput(try XCTUnwrap(outputView(card)), "finished card")
    }

    func testAStreamingCardsOutputShowsLinkLikeTextAsPlainText() throws {
        let rig = RunStoreRig()
        let (card, _) = makeCard(rig, record: try runningRecord(rig), expanded: true)

        rig.daemonPrints("run-1", linkBait)

        assertPlainOutput(try XCTUnwrap(outputView(card)), "streaming card")
    }

    func testTheSheetsOutputShowsLinkLikeTextAsPlainText() {
        let rig = RunStoreRig()
        let r = makeSheet(rig)
        r.sheet.editor.typeAsPerson("tail -f app.log")
        r.sheet.performRun(event: RunEvents.human(in: r.window))
        rig.daemonStartsLastRequest(runId: "run-1")

        rig.daemonPrints("run-1", linkBait)

        assertPlainOutput(r.sheet.output, "sheet output")
    }

    // MARK: Drawn in the order written, whatever letters the command holds

    func testAnExpandedCardDrawsTheCommandLeftToRightWhateverLettersItHolds() throws {
        let commands = [("Hebrew at both ends", "\u{05D0}bc echo \u{05EA}"),
                        ("Arabic at both ends", "\u{0627}abc \u{0645}"),
                        ("Hebrew on a later line", "echo ok\n\u{05D0}bc \u{05EA}")]
        for (name, script) in commands {
            let rig = RunStoreRig()
            let (card, _) = makeCard(rig, record: RunStoreRig.record(script: script), expanded: true)
            let field = try XCTUnwrap(RunViews.label("run-card-command", in: card), name)

            XCTAssertEqual(field.attributedStringValue.string, script, "\(name): the text itself is not changed")
            assertDrawnLeftToRight(field.attributedStringValue, name)
        }
    }
}
