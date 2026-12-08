import XCTest
import AppKit

// What the offered-command card tells a person about a click (the "feedback" slice of Run Command), judged
// from outside: the frames that reached the daemon, what the card handed to its pane, the card's status line,
// the run icon's drawn state, and everything app-control could read.
//
// Contract in brief:
//   1. HINT      The gestures are said in static text (the run icon's tooltip, the card's help). A plain click on
//                the run icon or on the command text shows the same words for a few seconds in an overlay bubble
//                that is a withheld root and omitted from app-control, and the icon says it saw the click. A plain
//                click sends nothing. Hover only changes drawing. Reduce Motion: no animation, no spinner.
//   2. RUNNING   ⌘ or Shift down from a person shows "pressed". A ⌘+click or ⌃Return that sends the start shows
//                "running" and disables the control until the daemon answers (started, refused) or the connection
//                is lost (then nothing re-enables a ⌘+click: the command may have started). Every further gesture
//                while waiting does nothing. Running is drawn only inside the withheld icon.
//   3. REFUSALS  Every reason the card itself refuses a run is a typed value with one sentence of its own, shown
//                in the status line inside the withheld outcome area. The daemon's codes have words too.
//   4. ALREADY RUN  Once this app ran an offer the card says "Run <how long ago>"; ⌘+click and ⌃Return on it send
//                nothing and say so; Shift+click still reviews, and the review's Run works.
//
// Nothing about a click, a refusal or a run may be readable by app-control: it is the agent that offered the
// command. The tests read what app-control reads through the same functions its replies are built from
// (`AppControlAX`, `AppControlHitTest`), and the screenshot redaction.
//
// How the tests are kept honest about wording: only the sentences the plan fixes are compared to a literal; every
// other sentence is compared through the table (`CommandOfferFeedbackText`) so rewording one changes no test.
// The guard's reason clears without comparing strings: by the typed `statusLine`, with the injected clock.
// No test sleeps: time is `rig.advance`, and the hint's own timer is ended by `card.endHint()`.

final class CommandOfferFeedbackTests: RunCommandTestCase {

    private typealias Fx = CardOfferFixtures

    // MARK: The exact words the plan fixes

    private let eligibleHint = "\u{2318}-click to run \u{00B7} Shift-click to review"
    private let reviewOnlyHint = "Shift-click to review"
    private let keyboardHint = "\u{2303}Return runs \u{00B7} Return reviews"
    private let hiddenText = RunOutputView.hiddenText

    // MARK: Helpers

    /// `makeOfferCard` with the Reduce Motion seam answered by the test (the machine's own setting must not
    /// matter). Same wiring: one test clock for the card, the offer store and the run store; 520 pt wide.
    private func makeFeedbackCard(offers list: [CommandOffer]? = [Fx.offer()], call: ToolCallData = Fx.call(),
                                  tag: String = Fx.tag, voiceOver: Bool = false, advertised: Bool = true,
                                  width: CGFloat = 520, settle: Bool = true, scroll: OfferCardScroll? = nil,
                                  reduceMotion: Bool = false, sharing shared: OfferCardRig? = nil) -> OfferCardRig {
        let runs = shared?.runs ?? RunStoreRig()
        let clock = runs.clock
        let store = shared?.offers ?? CommandOfferStore(defaults: makeIsolatedDefaults(), now: { clock.date })
        if shared == nil {
            store.featureAdvertised = { advertised }
            if let list { store.ingest(CommandOffersFrame(tag: tag, offers: list)) }
        }

        let log = OfferCardLog()
        var binding = CommandOfferBinding(
            tag: tag, offers: store, runs: runs.store,
            gate: runs.gate(voiceOver: voiceOver, allowsSynthetic: false, now: { clock.uptime }),
            now: { clock.date },
            copy: { log.copies.append($0) },
            presentReview: { review, _ in log.reviews.append(review) },
            popUpMenu: { menu, event, view in log.menus.append((menu: menu, event: event, view: view)) })
        binding.reduceMotion = { reduceMotion }
        let window = makeHostWindow()
        if width + 20 > window.contentView!.bounds.width {
            window.setContentSize(NSSize(width: width + 20, height: window.contentView!.bounds.height))
        }
        let card = CommandOfferCardView(data: call, binding: binding)
        card.translatesAutoresizingMaskIntoConstraints = false
        let host = scroll.map { installScrollView($0, in: window) } ?? window.contentView!
        host.addSubview(card)
        let widthConstraint = card.widthAnchor.constraint(equalToConstant: width)
        NSLayoutConstraint.activate([
            card.leadingAnchor.constraint(equalTo: host.leadingAnchor, constant: 10),
            card.topAnchor.constraint(equalTo: host.topAnchor, constant: scroll?.cardTop ?? 10),
            widthConstraint,
        ])
        let rig = OfferCardRig(runs: runs, offers: store, tag: tag, call: call, window: window, card: card,
                               log: log, widthConstraint: widthConstraint)
        rig.relayout()
        rig.takeFirstGuardSample()
        if settle { rig.advance(CommandOfferStore.renderGuardInterval) }
        return rig
    }

    /// A second card for the same offer on the same stores (the transcript dropped the first and built this).
    private func makeRebuiltCard(of rig: OfferCardRig) -> OfferCardRig {
        makeFeedbackCard(tag: rig.tag, sharing: rig)
    }

    /// A card whose command is more than a gesture may run at once (seven lines).
    private func tooLongCard() -> OfferCardRig {
        let command = Fx.lines(7)
        return makeFeedbackCard(offers: [Fx.offer(command: command)], call: Fx.call(command: command))
    }

    private func ctrlReturn(_ rig: OfferCardRig, isARepeat: Bool = false) {
        rig.card.keyDown(with: rig.key(36, "\r", [.control], isARepeat: isARepeat))
    }

    private func plainReturn(_ rig: OfferCardRig, isARepeat: Bool = false) {
        rig.card.keyDown(with: rig.key(36, "\r", isARepeat: isARepeat))
    }

    private func commandField(_ rig: OfferCardRig) throws -> NSTextField {
        try XCTUnwrap(RunViews.label("command-offer-command", in: rig.card), "the card shows its command")
    }

    private func statusField(_ rig: OfferCardRig) throws -> NSTextField {
        try XCTUnwrap(RunViews.label("command-offer-status", in: rig.card), "the card has a status line")
    }

    private func outcome(_ rig: OfferCardRig) throws -> CommandOfferOutcomeView {
        try XCTUnwrap(RunViews.first(CommandOfferOutcomeView.self, in: rig.card), "the card has an outcome container")
    }

    /// A person's mouse event over the middle of the command text.
    private func commandTextEvent(_ rig: OfferCardRig, _ type: NSEvent.EventType = .leftMouseDown,
                                  _ modifiers: NSEvent.ModifierFlags = []) throws -> NSEvent {
        let field = try commandField(rig)
        let point = field.convert(NSPoint(x: field.bounds.midX, y: field.bounds.midY), to: nil)
        return try XCTUnwrap(NSEvent.mouseEvent(with: type, location: point, modifierFlags: modifiers,
                                                timestamp: rig.clock.uptime, windowNumber: rig.window.windowNumber,
                                                context: nil, eventNumber: 4243, clickCount: 1, pressure: 1))
    }

    /// A plain click on the command text (the card's own mouse-down).
    private func clickCommandText(_ rig: OfferCardRig) throws {
        rig.card.mouseDown(with: try commandTextEvent(rig))
    }

    private func pointerEvent(_ type: NSEvent.EventType, _ rig: OfferCardRig) throws -> NSEvent {
        let point = rig.icon.convert(NSPoint(x: rig.icon.bounds.midX, y: rig.icon.bounds.midY), to: nil)
        return try XCTUnwrap(NSEvent.enterExitEvent(with: type, location: point, modifierFlags: [],
                                                    timestamp: rig.clock.uptime, windowNumber: rig.window.windowNumber,
                                                    context: nil, eventNumber: 1, trackingNumber: 1, userData: nil))
    }

    private func hover(_ rig: OfferCardRig) throws { rig.icon.mouseEntered(with: try pointerEvent(.mouseEntered, rig)) }
    private func unhover(_ rig: OfferCardRig) throws { rig.icon.mouseExited(with: try pointerEvent(.mouseExited, rig)) }

    private func spin(_ seconds: TimeInterval = 0.02) { RunLoop.current.run(until: Date().addingTimeInterval(seconds)) }

    /// ⌘+click, then the daemon's answer to nothing yet: the start is in flight. Returns its request id.
    @discardableResult
    private func startRun(_ rig: OfferCardRig, file: StaticString = #filePath, line: UInt = #line) -> String {
        rig.commandClick()
        guard let id = rig.sent.cardOfferStarts.last?.clientRequestId else {
            XCTFail("harness: the ⌘+click sent no start", file: file, line: line)
            return ""
        }
        return id
    }

    /// The words the card must show for `line`, through the table.
    private func words(_ line: CommandOfferStatusLine) -> String {
        switch line {
        case .none: return ""
        case .refusal(let reason): return CommandOfferFeedbackText.text(for: reason)
        case .reviewFirst(let reason): return reason
        case .daemonRefused(let code): return CommandOfferFeedbackText.text(forDaemonCode: code) ?? "<no words for \(code)>"
        }
    }

    /// The card shows `expected` in its status line, drawn inside the outcome area, and nothing was sent or opened.
    private func assertRefusedOnTheCard(_ rig: OfferCardRig, _ expected: CommandOfferStatusLine, _ what: String,
                                        file: StaticString = #filePath, line: UInt = #line) throws {
        XCTAssertEqual(rig.card.statusLine, expected, what, file: file, line: line)
        XCTAssertEqual(rig.card.statusText, words(expected), "\(what): statusText is the line's words", file: file, line: line)
        XCTAssertFalse(words(expected).isEmpty, "\(what): there are words", file: file, line: line)
        rig.relayout()
        let field = try statusField(rig)
        XCTAssertEqual(field.stringValue, words(expected), "\(what): drawn", file: file, line: line)
        XCTAssertTrue(RunViews.isVisible(field), "\(what): shown", file: file, line: line)
        XCTAssertTrue(field.isDescendant(of: try outcome(rig)), "\(what): inside the outcome area", file: file, line: line)
        XCTAssertEqual(rig.sent.anyStartCount, 0, "\(what): a start was sent", file: file, line: line)
        XCTAssertTrue(rig.log.reviews.isEmpty, "\(what): a review was opened", file: file, line: line)
    }

    // MARK: What app-control reads

    private static let needles = ["review", "click", "run", "ran", "hint", "return", "shift", "play", "card", "offered",
                                  "status", "command", "just", "connection", "already", "not", "scroll", "ago",
                                  "bubble", "outcome", "hidden", "icon"]

    /// What `tree` prints for `v`: a mirror of `AppControlServer.node` (which is private to the server), built from
    /// the same `AppControlAX` functions.
    private func treeNode(_ v: NSView, in w: NSWindow, allowsSynthetic: Bool) -> [String: Any]? {
        if v.isHidden { return nil }
        if AppControlAX.isOmitted(v, allowsSynthetic: allowsSynthetic) { return nil }
        let height = Double(w.contentView?.bounds.height ?? 0)
        let frame = AppControlGeometry.topLeftRect(viewFrameInWindow: v.convert(v.bounds, to: nil), contentHeight: height)
        if AppControlAX.isWithheldRoot(v), AppControlAX.isWithheld(v, allowsSynthetic: allowsSynthetic) {
            return ["class": String(describing: type(of: v)), "text": AppControlAX.withheldText(for: v), "frame": frame]
        }
        var node: [String: Any] = ["class": String(describing: type(of: v)), "frame": frame]
        if let text = AppControlAX.text(of: v, allowsSynthetic: allowsSynthetic) { node["text"] = text }
        if let tip = v.toolTip { node["tooltip"] = tip }
        if let label = v.accessibilityLabel(), !label.isEmpty { node["label"] = label }
        let kids = v.subviews.compactMap { treeNode($0, in: w, allowsSynthetic: allowsSynthetic) }
        if !kids.isEmpty { node["children"] = kids }
        return node
    }

    private func windowMiddle(_ view: NSView) -> NSPoint {
        view.convert(NSPoint(x: view.bounds.midX, y: view.bounds.midY), to: nil)
    }

    /// Where a `hittest` or a `click` is aimed: the run icon, the card, its copy button, its command text and its
    /// outcome area. Taken once so a before and an after read the same points.
    private func probePoints(_ rig: OfferCardRig) -> [NSPoint] {
        var points = [windowMiddle(rig.icon), windowMiddle(rig.card), windowMiddle(rig.card.copyButton)]
        if let field = RunViews.label("command-offer-command", in: rig.card) { points.append(windowMiddle(field)) }
        if let area = RunViews.first(CommandOfferOutcomeView.self, in: rig.card) { points.append(windowMiddle(area)) }
        return points
    }

    private func json(_ object: Any) -> String {
        guard JSONSerialization.isValidJSONObject(object),
              let data = try? JSONSerialization.data(withJSONObject: object, options: [.sortedKeys, .withoutEscapingSlashes]) else {
            return "\(object)"
        }
        // An address in a description is not a reading.
        return String(decoding: data, as: UTF8.self)
            .replacingOccurrences(of: "0x[0-9a-fA-F]+", with: "0xADDR", options: .regularExpression)
    }

    private func hitList(_ hits: [AppControlHit]) -> [[String: Any]] {
        hits.map { ["cls": $0.cls, "text": $0.text ?? "", "rect": NSStringFromRect($0.rectInWindow)] }
    }

    /// Everything app-control's read commands say about the window, as one string: `tree`, `ax`, the accessibility
    /// hits, `find` for a spread of words, and the `hittest` report and `click` reply at each of `points`.
    private func appControlReads(_ rig: OfferCardRig, points: [NSPoint], allowsSynthetic: Bool = false) throws -> String {
        let window = rig.window
        let content = try XCTUnwrap(window.contentView)
        content.layoutSubtreeIfNeeded()
        var out: [String: Any] = [:]
        out["tree"] = treeNode(content, in: window, allowsSynthetic: allowsSynthetic) ?? [:]
        out["ax"] = AppControlAX.dump(content, 0, allowsSynthetic: allowsSynthetic)
        out["hits"] = hitList(AppControlAX.hits(under: content, in: window, allowsSynthetic: allowsSynthetic))
        var found: [String: Any] = [:]
        for needle in Self.needles {
            found[needle] = hitList(AppControlAX.matches(needle, in: window, allowsSynthetic: allowsSynthetic))
        }
        out["find"] = found
        var hit: [String: Any] = [:]
        for (index, point) in points.enumerated() {
            hit["report\(index)"] = AppControlHitTest.report(in: window, at: point, allowsSynthetic: allowsSynthetic)
            hit["reply\(index)"] = AppControlAX.hitReply(in: window, at: point, allowsSynthetic: allowsSynthetic)
        }
        out["hittest"] = hit
        return json(out)
    }

    private func assertSameReads(_ before: String, _ after: String, _ what: String,
                                 file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(after, before, "\(what): app-control reads something different", file: file, line: line)
    }

    // MARK: Geometry

    private struct Geometry {
        let card: NSRect
        let icon: NSRect
        let command: NSRect
        let intrinsic: NSSize
    }

    private func geometry(_ rig: OfferCardRig) throws -> Geometry {
        rig.relayout()
        return Geometry(card: rig.card.frame, icon: rig.icon.convert(rig.icon.bounds, to: nil),
                        command: try commandField(rig).convert(try commandField(rig).bounds, to: nil),
                        intrinsic: rig.card.intrinsicContentSize)
    }

    private func assertSameGeometry(_ rig: OfferCardRig, as before: Geometry, _ what: String,
                                    file: StaticString = #filePath, line: UInt = #line) throws {
        let now = try geometry(rig)
        func same(_ a: NSRect, _ b: NSRect) -> Bool {
            abs(a.minX - b.minX) < 0.5 && abs(a.minY - b.minY) < 0.5 && abs(a.width - b.width) < 0.5 && abs(a.height - b.height) < 0.5
        }
        XCTAssertTrue(same(now.card, before.card), "\(what): the card's frame changed \(before.card) -> \(now.card)", file: file, line: line)
        XCTAssertEqual(now.card.height, before.card.height, accuracy: 0.5, "\(what): the card's height", file: file, line: line)
        XCTAssertTrue(same(now.icon, before.icon), "\(what): the run icon moved", file: file, line: line)
        XCTAssertTrue(same(now.command, before.command), "\(what): the command text moved", file: file, line: line)
        XCTAssertEqual(now.intrinsic.height, before.intrinsic.height, accuracy: 0.5, "\(what): the card's intrinsic height",
                       file: file, line: line)
    }

    /// stderr while `body` ran: AppKit reports an unsatisfiable constraint there under xcodebuild.
    private func standardError(during body: () -> Void) -> String {
        fflush(stderr)
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("stderr-\(UUID().uuidString)")
        let file = open(url.path, O_CREAT | O_RDWR, 0o600)
        let saved = dup(STDERR_FILENO)
        dup2(file, STDERR_FILENO)
        defer { try? FileManager.default.removeItem(at: url) }
        body()
        fflush(stderr)
        dup2(saved, STDERR_FILENO)
        close(saved)
        close(file)
        return (try? String(contentsOf: url, encoding: .utf8)) ?? ""
    }

    // MARK: - The words

    // Mutation killed: a sentence reworded or dropped, two reasons given the same sentence, a sentence that
    // names the command, a daemon code with no words of its own, the card and the daemon table drifting apart.

    func testTheHintWordsAreExactlyThePlannedOnes() {
        XCTAssertEqual(CommandOfferCardView.runTooltip, eligibleHint)
        XCTAssertEqual(CommandOfferCardView.keyboardHint, keyboardHint)
    }

    func testEveryRefusalHasNonEmptyDistinctWordsThatNameNoCommand() {
        let texts = CommandOfferRefusal.allCases.map { CommandOfferFeedbackText.text(for: $0) }
        XCTAssertFalse(texts.isEmpty)
        for (reason, text) in zip(CommandOfferRefusal.allCases, texts) {
            XCTAssertFalse(text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, "\(reason) has words")
        }
        XCTAssertEqual(Set(texts).count, texts.count, "no two reasons share a sentence: \(texts)")
        let commands = [Fx.command, "git status", "git log -3", "rm -rf /tmp/x", "make deploy", "echo hi"]
        for text in texts + CommandOfferFeedbackText.daemonCodes.compactMap({ CommandOfferFeedbackText.text(forDaemonCode: $0) }) {
            for command in commands {
                XCTAssertFalse(text.contains(command), "a sentence names a command: \(text)")
            }
        }
    }

    func testTheSentencesThePlanFixesAreExact() {
        XCTAssertEqual(CommandOfferFeedbackText.text(for: .guardNotPassed), "Just appeared: try again in a moment")
        XCTAssertEqual(CommandOfferFeedbackText.text(for: .notWhollyOnScreen),
                       "Scroll the whole command into view to run it, or Shift+click to review.")
        XCTAssertEqual(CommandOfferFeedbackText.text(for: .notConnected), "Not connected")
        XCTAssertEqual(CommandOfferFeedbackText.text(for: .alreadyRun), "Already run: Shift-click to review and run it again")
        XCTAssertEqual(CommandOfferFeedbackText.text(for: .connectionLost), "Connection lost; the command may have started.")
    }

    func testEveryDaemonCodeHasItsOwnWordsAndTheRefusalSentenceIsTheSameText() {
        XCTAssertEqual(Set(CommandOfferFeedbackText.daemonCodes),
                       ["offer_not_live", "offer_wrong_gesture", "offer_needs_review", "offer_too_new", "offer_changed"])
        XCTAssertEqual(Set(CommandOfferFeedbackText.daemonCodes).count, CommandOfferFeedbackText.daemonCodes.count)
        var seen: [String] = []
        for code in CommandOfferFeedbackText.daemonCodes {
            let text = CommandOfferFeedbackText.text(forDaemonCode: code)
            XCTAssertNotNil(text, "\(code) has words")
            guard let text else { continue }
            XCTAssertFalse(text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, code)
            seen.append(text)
            for detail in ["", "That offer is not live (state: not_runnable_here)."] {
                let sentence = RunCommandRefusalText.sentence(for: RunCommandRefusedWire(clientRequestId: "r", code: code, detail: detail))
                XCTAssertEqual(sentence, text, "\(code): the one sentence a refusal shows is the table's (detail \(detail.debugDescription))")
            }
        }
        XCTAssertEqual(Set(seen).count, seen.count, "no two codes share a sentence: \(seen)")
        XCTAssertNil(CommandOfferFeedbackText.text(forDaemonCode: "not_an_offer_code"), "only the daemon's offer codes have words here")
        XCTAssertNil(CommandOfferFeedbackText.text(forDaemonCode: ""))
    }

    // MARK: - 1. The hint is static text

    // Mutation killed: a tooltip or help that changes with hover, click, focus, liveness or run state (readable
    // by an agent); a tooltip that lost the review reason; the old "+click" wording.

    func testAnEligibleCardsRunIconTooltipIsTheStaticHint() {
        let rig = makeFeedbackCard()

        XCTAssertTrue(rig.card.hasRunControl, "harness")
        XCTAssertEqual(rig.icon.toolTip, CommandOfferCardView.runTooltip)
        XCTAssertEqual(rig.icon.toolTip, eligibleHint)
    }

    func testAnIneligibleCardsTooltipLeadsWithReviewAndKeepsWhyOneGestureWillNotRunIt() {
        let narrow = CardTextMetrics.line(40)
        let cases: [(name: String, rig: OfferCardRig, reason: String)] = [
            ("seven lines", tooLongCard(), CommandOfferRules.tooLongReason),
            ("a hidden character", makeFeedbackCard(offers: [Fx.offer(command: "echo \u{202E}hi")], call: Fx.call(command: "echo \u{202E}hi")),
             CommandOfferRules.hiddenCharactersReason),
            ("a line wider than the card", makeFeedbackCard(offers: [Fx.offer(command: narrow)], call: Fx.call(command: narrow),
                                                            width: CardTextMetrics.cardWidth(fitting: 20)),
             CommandOfferRules.tooWideReason),
        ]
        for c in cases {
            let tip = c.rig.icon.toolTip ?? ""
            XCTAssertTrue(c.rig.card.hasRunControl, "harness: \(c.name)")
            XCTAssertTrue(tip.hasPrefix(reviewOnlyHint), "\(c.name): the tooltip leads with the one gesture that works: \(tip)")
            XCTAssertTrue(tip.hasSuffix(c.reason), "\(c.name): and ends with why: \(tip)")
            XCTAssertFalse(tip.contains(eligibleHint), "\(c.name): it does not promise ⌘-click: \(tip)")
        }
    }

    func testTheTooltipAndTheHelpAreTheSameOnEveryCardOfTheSameKindWhetherOrNotAnyIsHovered() throws {
        let a = makeFeedbackCard()
        let other = "git diff --stat"
        let b = makeFeedbackCard(offers: [Fx.offer(command: other, id: "offer-b")], call: Fx.call(command: other))
        XCTAssertEqual(a.icon.toolTip, b.icon.toolTip, "two eligible cards")
        XCTAssertEqual(a.card.accessibilityHelp(), b.card.accessibilityHelp(), "two cards' help")

        try hover(a)

        XCTAssertEqual(a.icon.toolTip, b.icon.toolTip, "the hovered card says the same as the other")
        XCTAssertEqual(a.card.accessibilityHelp(), b.card.accessibilityHelp())
        let longA = tooLongCard(), longB = tooLongCard()
        XCTAssertEqual(longA.icon.toolTip, longB.icon.toolTip, "two cards over the limit")
        XCTAssertEqual(longA.card.accessibilityHelp(), longB.card.accessibilityHelp())
    }

    func testTheCardsHelpIsAGestureHintWhateverItsLivenessFocusHoverOrRunState() throws {
        let rig = makeFeedbackCard()
        let help = try XCTUnwrap(rig.card.accessibilityHelp(), "a card with an offer has help")
        XCTAssertFalse(help.isEmpty)
        XCTAssertTrue([keyboardHint, eligibleHint].contains(help), "help is one of the gesture hints: \(help)")

        try hover(rig)
        XCTAssertEqual(rig.card.accessibilityHelp(), help, "hovered")
        try unhover(rig)
        rig.click()
        XCTAssertEqual(rig.card.accessibilityHelp(), help, "after a plain click")
        rig.card.endHint()
        XCTAssertTrue(rig.window.makeFirstResponder(rig.card), "harness")
        XCTAssertEqual(rig.card.accessibilityHelp(), help, "with keyboard focus")
        rig.commandClick()
        XCTAssertEqual(rig.card.accessibilityHelp(), help, "while running")
        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
        XCTAssertEqual(rig.card.accessibilityHelp(), help, "after the run started")

        for state in [CommandOfferState.expired, .replaced, .expiredSession] {
            let gone = makeFeedbackCard(offers: [Fx.offer(state: state)])
            XCTAssertEqual(gone.card.accessibilityHelp(), help, "an offer that is \(state): the same help")
        }
        XCTAssertFalse((tooLongCard().card.accessibilityHelp() ?? "").isEmpty, "a card over the limit has help too")
    }

    func testTheTooltipDoesNotChangeWithHoverClickOrRunning() throws {
        let rig = makeFeedbackCard()
        let tip = rig.icon.toolTip

        try hover(rig)
        XCTAssertEqual(rig.icon.toolTip, tip, "hovered")
        try unhover(rig)
        rig.click()
        XCTAssertEqual(rig.icon.toolTip, tip, "after a plain click")
        rig.card.endHint()
        XCTAssertEqual(rig.icon.toolTip, tip, "after the hint ended")
        rig.commandClick()
        XCTAssertEqual(rig.icon.toolTip, tip, "while running")
    }

    // MARK: A plain click shows the hint in an overlay

    // Mutation killed: a plain click that runs or reviews; a hint that never shows, shows the wrong words, shows
    // for a click app-control made, never ends, or stays in the layout (the card grows).

    func testTheHintBubbleIsHiddenUntilAClick() {
        let rig = makeFeedbackCard()

        XCTAssertTrue(rig.card.hintBubble.isHidden)
        XCTAssertEqual(rig.icon.display, .normal)
    }

    func testAPlainClickOnTheRunIconShowsTheEligibleHintSendsNothingAndAcknowledgesTheClick() {
        let rig = makeFeedbackCard()
        _ = rig.window.makeFirstResponder(nil)
        XCTAssertFalse(rig.window.firstResponder === rig.card, "harness: the card has no keyboard focus")

        rig.click()

        XCTAssertFalse(rig.card.hintBubble.isHidden, "the hint shows")
        XCTAssertEqual(rig.card.hintBubble.text, eligibleHint)
        XCTAssertEqual(rig.icon.display, .acknowledged, "the icon says it saw the click")
        rig.assertNothingHappened("for a plain click")
        XCTAssertEqual(rig.card.statusLine, .none)
        XCTAssertEqual(rig.card.statusText, "")
        XCTAssertFalse(rig.card.isStartPending)
    }

    func testAPlainClickOnACardOverTheLimitShowsTheReviewOnlyHint() {
        let rig = tooLongCard()
        XCTAssertFalse(rig.window.firstResponder === rig.card, "harness: the card has no keyboard focus")

        rig.click()

        XCTAssertFalse(rig.card.hintBubble.isHidden)
        XCTAssertEqual(rig.card.hintBubble.text, reviewOnlyHint)
        rig.assertNothingHappened("for a plain click")
        XCTAssertEqual(rig.card.statusLine, .none, "a plain click is not a refused run")
    }

    func testAPlainClickOnTheCommandTextShowsTheSameHintAndSendsNothing() throws {
        for (name, rig) in [("eligible", makeFeedbackCard()), ("over the limit", tooLongCard())] {
            XCTAssertFalse(rig.window.firstResponder === rig.card, "harness: \(name): no keyboard focus")
            let expected = name == "eligible" ? eligibleHint : reviewOnlyHint

            try clickCommandText(rig)

            XCTAssertFalse(rig.card.hintBubble.isHidden, "\(name): the hint shows")
            // A click may give the card the keyboard (then it says the keyboard forms instead).
            let expectedNow = rig.card.window?.firstResponder === rig.card ? keyboardHint : expected
            XCTAssertEqual(rig.card.hintBubble.text, expectedNow, name)
            rig.assertNothingHappened("for a plain click on the command text (\(name))")
            XCTAssertEqual(rig.card.statusLine, .none, name)
        }
    }

    func testWithKeyboardFocusAPlainClickSaysTheKeyboardForms() throws {
        for onText in [false, true] {
            let rig = makeFeedbackCard()
            XCTAssertTrue(rig.window.makeFirstResponder(rig.card), "harness")
            XCTAssertTrue(rig.card.window?.firstResponder === rig.card, "harness")

            if onText { try clickCommandText(rig) } else { rig.click() }

            XCTAssertFalse(rig.card.hintBubble.isHidden, "on the \(onText ? "text" : "icon")")
            XCTAssertEqual(rig.card.hintBubble.text, keyboardHint, "on the \(onText ? "text" : "icon")")
            rig.assertNothingHappened("for a plain click with keyboard focus")
        }
    }

    func testEndingTheHintHidesItAndTheIconRestsAgainAndTheCardStillWorks() {
        let rig = makeFeedbackCard()
        rig.click()
        XCTAssertFalse(rig.card.hintBubble.isHidden, "harness")
        XCTAssertEqual(rig.icon.display, .acknowledged, "harness")

        rig.card.endHint()

        XCTAssertTrue(rig.card.hintBubble.isHidden)
        XCTAssertEqual(rig.icon.display, .normal)
        XCTAssertTrue(rig.icon.isEnabled)
        rig.commandClick()
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "a ⌘+click after the hint still runs once")
    }

    func testAPlainClickAfterTheHintEndedShowsItAgain() {
        let rig = makeFeedbackCard()
        rig.click()
        rig.card.endHint()
        XCTAssertTrue(rig.card.hintBubble.isHidden, "harness")

        rig.click()

        XCTAssertFalse(rig.card.hintBubble.isHidden)
        XCTAssertEqual(rig.card.hintBubble.text, eligibleHint)
    }

    func testAPlainClickDoesNotOpenAReviewOrAMenuWithVoiceOverOn() {
        let rig = makeFeedbackCard(voiceOver: true)

        rig.click()
        try? clickCommandText(rig)

        rig.assertNothingHappened("for plain clicks with VoiceOver on")
    }

    func testAPlainClickThatAppControlMadeShowsNoHint() throws {
        let rig = makeFeedbackCard()
        let onText = try commandTextEvent(rig)

        rig.asAppControl { rig.click() }
        XCTAssertTrue(rig.card.hintBubble.isHidden, "a synthetic plain click on the icon")
        XCTAssertEqual(rig.icon.display, .normal, "and no acknowledgement")

        rig.asAppControl { rig.card.mouseDown(with: onText) }
        XCTAssertTrue(rig.card.hintBubble.isHidden, "a synthetic plain click on the command text")

        XCTAssertEqual(rig.sent.anyStartCount, 0)
        XCTAssertTrue(rig.log.reviews.isEmpty)
        XCTAssertEqual(rig.card.statusLine, .none, "and the card says nothing")
    }

    func testAMouseDownAppControlStampedShowsNoHintEither() throws {
        let rig = makeFeedbackCard()
        let raw = rig.mouse(.leftMouseDown, [])
        let cgEvent = try XCTUnwrap(raw.cgEvent)
        cgEvent.flags = []
        cgEvent.setIntegerValueField(.mouseEventClickState, value: 1)
        cgEvent.setIntegerValueField(.eventSourceUserData, value: SyntheticInputGate.marker)
        let stamped = try XCTUnwrap(NSEvent(cgEvent: cgEvent))
        XCTAssertTrue(SyntheticInputGate.isSynthetic(stamped), "harness: stamped")

        rig.icon.mouseDown(with: stamped)
        rig.up()

        XCTAssertTrue(rig.card.hintBubble.isHidden)
        XCTAssertEqual(rig.icon.display, .normal)
        XCTAssertEqual(rig.sent.anyStartCount, 0)
    }

    func testAPlainClickNeverChangesTheCardsFrameOrHeight() throws {
        for onText in [false, true] {
            let rig = makeFeedbackCard()
            let before = try geometry(rig)

            if onText { try clickCommandText(rig) } else { rig.click() }
            XCTAssertFalse(rig.card.hintBubble.isHidden, "harness: the hint is up")

            try assertSameGeometry(rig, as: before, "with the hint showing (click on the \(onText ? "text" : "icon"))")
            rig.card.endHint()
            try assertSameGeometry(rig, as: before, "after the hint ended")
        }
    }

    func testTheHintBubbleIsNotPartOfTheCardsLayoutOrTheHeightItReportsToItsHost() throws {
        let rig = makeFeedbackCard()
        var heightChanges = 0
        rig.card.onHeightChange = { heightChanges += 1 }

        rig.click()
        rig.relayout()
        rig.card.endHint()
        rig.relayout()

        XCTAssertEqual(heightChanges, 0, "a hint never asks its host to re-measure the card")
        XCTAssertEqual(rig.card.statusText, "")
    }

    // MARK: Hover is only drawing

    // Mutation killed: hover that puts text, a tooltip or a frame where app-control can read it; a hover state
    // that sticks.

    func testHoverOnlyChangesHowTheIconIsDrawn() throws {
        let rig = makeFeedbackCard()
        let points = probePoints(rig)
        rig.relayout()
        let before = try appControlReads(rig, points: points)
        let geometryBefore = try geometry(rig)

        try hover(rig)

        XCTAssertEqual(rig.icon.display, .hover)
        rig.relayout()
        assertSameReads(before, try appControlReads(rig, points: points), "with the pointer over the run icon")
        try assertSameGeometry(rig, as: geometryBefore, "with the pointer over the run icon")
        XCTAssertEqual(rig.icon.toolTip, eligibleHint)
        XCTAssertTrue(rig.card.hintBubble.isHidden, "hover does not show the bubble")
        rig.assertNothingHappened("for hover")

        try unhover(rig)

        XCTAssertEqual(rig.icon.display, .normal)
        rig.relayout()
        assertSameReads(before, try appControlReads(rig, points: points), "with the pointer away again")
    }

    func testHoverAndMovingOffAreHarmlessOnACardOverTheLimitToo() throws {
        let rig = tooLongCard()
        let points = probePoints(rig)
        rig.relayout()
        let before = try appControlReads(rig, points: points)

        try hover(rig)
        XCTAssertEqual(rig.icon.display, .hover)
        rig.relayout()
        assertSameReads(before, try appControlReads(rig, points: points), "hovered, over the limit")
        try unhover(rig)

        XCTAssertEqual(rig.icon.display, .normal)
        rig.assertNothingHappened("for hover")
    }

    // MARK: A plain click and the hint are invisible to app-control

    // Mutation killed: a new outcome element (the bubble, the acknowledgement) readable by app-control.

    func testAPlainClickAndTheHintBubbleChangeNothingAppControlReads() throws {
        for onText in [false, true] {
            let rig = makeFeedbackCard()
            // The same keyboard focus before and after: whether a click moves focus is not what this reads.
            XCTAssertTrue(rig.window.makeFirstResponder(rig.card), "harness")
            let points = probePoints(rig)
            rig.relayout()
            let before = try appControlReads(rig, points: points)

            if onText { try clickCommandText(rig) } else { rig.click() }
            XCTAssertFalse(rig.card.hintBubble.isHidden, "harness: the hint is up")
            rig.relayout()

            assertSameReads(before, try appControlReads(rig, points: points),
                            "with the hint showing (click on the \(onText ? "text" : "icon"))")
        }
    }

    func testTheHintBubbleIsAWithheldRootOmittedFromEveryReadAndNamedByNoReply() throws {
        let rig = makeFeedbackCard()
        rig.click()
        rig.relayout()
        let bubble = rig.card.hintBubble
        XCTAssertFalse(bubble.isHidden, "harness")
        let bubbleClass = String(describing: type(of: bubble))
        let banned = [bubbleClass, "CommandRunIconView", "CommandOfferOutcomeView"]

        XCTAssertTrue(AppControlAX.isWithheldRoot(bubble), "a withheld root")
        XCTAssertTrue(AppControlAX.isOmitted(bubble, allowsSynthetic: false), "omitted from the real app's reads")
        XCTAssertFalse(AppControlAX.isOmitted(bubble, allowsSynthetic: true), "a QA build reads it")
        XCTAssertTrue(AppControlAX.isWithheldRoot(rig.icon), "the icon stays a withheld root")

        let content = try XCTUnwrap(rig.window.contentView)
        for (what, view) in [("the bubble", bubble as NSView), ("the run icon", rig.icon as NSView)] {
            let point = windowMiddle(view)
            let report = AppControlHitTest.report(in: rig.window, at: point, allowsSynthetic: false)
            let chain = (report["chain"] as? [[String: Any]] ?? []).compactMap { $0["class"] as? String }
            for name in banned { XCTAssertFalse(chain.contains(name), "\(what): hittest names \(name): \(chain)") }
            if view === rig.icon {
                XCTAssertTrue(chain.contains("CommandOfferCardView"), "\(what): the card is named: \(chain)")
            }
            let reply = AppControlAX.hitReply(in: rig.window, at: point, allowsSynthetic: false)
            XCTAssertFalse(banned.contains(reply), "\(what): the click reply names \(reply)")
        }
        let tree = json(treeNode(content, in: rig.window, allowsSynthetic: false) ?? [:])
        XCTAssertFalse(tree.contains(bubbleClass), "the tree names the bubble")
        let bubbleRect = bubble.convert(bubble.bounds, to: nil)
        for needle in [bubbleClass.lowercased(), "hintbubble", "bubble"] {
            let real = AppControlAX.matches(needle, in: rig.window, allowsSynthetic: false)
            XCTAssertFalse(real.contains { $0.cls == bubbleClass }, "find \(needle) names the bubble")
            XCTAssertFalse(real.contains { NSEqualRects($0.rectInWindow, bubbleRect) }, "find \(needle) places the bubble")
        }
        XCTAssertEqual(AppControlAX.hits(under: content, in: rig.window, allowsSynthetic: false)
            .filter { NSEqualRects($0.rectInWindow, bubbleRect) }.count, 0, "the accessibility hits do not place the bubble")
        let axReal = try? AppControlAX.axTarget(classContaining: bubbleClass.lowercased(), in: rig.window, allowsSynthetic: false)
        XCTAssertNil(axReal, "ax --class finds no bubble in the real app")
        XCTAssertNoThrow(try AppControlAX.axTarget(classContaining: bubbleClass.lowercased(), in: rig.window, allowsSynthetic: true),
                         "but a QA build does")
    }

    func testAScreenshotPaintsOverTheRunIconAndTheHintBubble() throws {
        let rig = makeFeedbackCard()
        rig.click()
        rig.relayout()
        XCTAssertFalse(rig.card.hintBubble.isHidden, "harness")

        let targets = try ScreenshotRedaction.terminalTargets(in: rig.window)

        func area(_ view: NSView) -> NSRect { view.convert(view.bounds, to: nil).standardized }
        func covers(_ view: NSView) -> Bool {
            let rect = area(view)
            return targets.contains {
                abs($0.rect.minX - rect.minX) < 0.5 && abs($0.rect.minY - rect.minY) < 0.5
                    && abs($0.rect.width - rect.width) < 0.5 && abs($0.rect.height - rect.height) < 0.5
            }
        }
        XCTAssertTrue(covers(rig.icon), "the run icon is painted over: \(targets.map(\.rect))")
        XCTAssertTrue(covers(rig.card.hintBubble), "the hint bubble is painted over: \(targets.map(\.rect))")
        for view in [rig.icon, rig.card.hintBubble] as [NSView] {
            let rect = area(view)
            let target = targets.first { abs($0.rect.minX - rect.minX) < 0.5 && abs($0.rect.minY - rect.minY) < 0.5 }
            XCTAssertEqual(target?.label, hiddenText, "\(type(of: view)) is labelled with the fixed text")
        }
    }

    // MARK: - 2. Pressed

    // Mutation killed: a pressed state that shows for a synthetic click, inside the guard, for a plain click or
    // a Control-click, or that sticks after the mouse is released away from the icon.

    func testAPersonsCommandOrShiftMouseDownShowsPressedUntilTheMouseIsUp() {
        for modifier in [NSEvent.ModifierFlags.command, .shift] {
            let rig = makeFeedbackCard()

            rig.down([modifier])
            XCTAssertEqual(rig.icon.display, .pressed, "down with \(modifier.rawValue)")

            rig.up([modifier])
            XCTAssertNotEqual(rig.icon.display, .pressed, "up with \(modifier.rawValue)")
        }
    }

    func testAShiftClickEndsBackAtRestAndACommandClickEndsRunning() {
        let shift = makeFeedbackCard()
        shift.shiftClick()
        XCTAssertEqual(shift.icon.display, .normal, "a review is not a run")
        XCTAssertEqual(shift.log.reviews.count, 1, "harness")
        XCTAssertTrue(shift.icon.isEnabled)

        let command = makeFeedbackCard()
        command.commandClick()
        XCTAssertEqual(command.icon.display, .running)
    }

    func testAMouseUpAwayFromTheIconEndsPressedAndSendsNothing() {
        for modifier in [NSEvent.ModifierFlags.command, .shift] {
            let rig = makeFeedbackCard()
            rig.down([modifier])
            XCTAssertEqual(rig.icon.display, .pressed, "harness")

            rig.up([modifier], inside: false)

            XCTAssertEqual(rig.icon.display, .normal, "released away from the icon (\(modifier.rawValue))")
            rig.assertNothingHappened("for a click released away from the icon")
            XCTAssertTrue(rig.icon.isEnabled)
        }
    }

    func testNoPressedStateForASyntheticMouseDownTheFirstSecondAPlainClickOrAControlClick() {
        let synthetic = makeFeedbackCard()
        synthetic.asAppControl { synthetic.down([.command]) }
        XCTAssertEqual(synthetic.icon.display, .normal, "a click app-control made")
        synthetic.asAppControl { synthetic.down([.shift]) }
        XCTAssertEqual(synthetic.icon.display, .normal, "a Shift-click app-control made")

        let early = makeFeedbackCard(settle: false)
        early.setClock(secondsAfterAppearance: 0.3)
        early.down([.command])
        XCTAssertNotEqual(early.icon.display, .pressed, "inside the first second")
        early.up([.command])
        early.down([.shift])
        XCTAssertNotEqual(early.icon.display, .pressed, "a Shift-click inside the first second")

        let plain = makeFeedbackCard()
        plain.down()
        XCTAssertNotEqual(plain.icon.display, .pressed, "a plain click")

        let control = makeFeedbackCard()
        control.down([.control])
        XCTAssertNotEqual(control.icon.display, .pressed, "a Control-click (the menu)")
        XCTAssertEqual(control.sent.anyStartCount, 0)
    }

    func testARefusedRunReturnsTheControlToRestEnabledAndNotPending() {
        let rig = tooLongCard()

        rig.down([.command])
        XCTAssertEqual(rig.icon.display, .pressed, "harness")
        rig.up([.command])

        XCTAssertEqual(rig.card.statusLine, .reviewFirst(reason: CommandOfferRules.tooLongReason), "harness: refused")
        XCTAssertEqual(rig.icon.display, .normal)
        XCTAssertTrue(rig.icon.isEnabled)
        XCTAssertFalse(rig.card.isStartPending)
    }

    func testPressedChangesNothingAppControlReadsAndNothingInTheLayout() throws {
        let rig = makeFeedbackCard()
        let points = probePoints(rig)
        rig.relayout()
        let before = try appControlReads(rig, points: points)
        let geometryBefore = try geometry(rig)

        rig.down([.command])
        XCTAssertEqual(rig.icon.display, .pressed, "harness")
        rig.relayout()

        assertSameReads(before, try appControlReads(rig, points: points), "while pressed")
        try assertSameGeometry(rig, as: geometryBefore, "while pressed")
        XCTAssertEqual(rig.icon.toolTip, eligibleHint)
    }

    // MARK: - 2. Running

    // Mutation killed: a plain click that runs; a Running control that is not disabled; a second ⌘+click, Shift+
    // click, ⌃Return, Return or key repeat that sends or opens something; a state that never ends, or that ends
    // on another request's answer; a ⌘+click that is allowed again after the connection dropped.

    func testACommandClickThatPassesEveryCheckSendsOneStartAndTheControlShowsRunning() {
        let rig = makeFeedbackCard()

        rig.commandClick()

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1)
        XCTAssertEqual(rig.icon.display, .running)
        XCTAssertFalse(rig.icon.isEnabled)
        XCTAssertTrue(rig.card.isStartPending)
        XCTAssertFalse(rig.card.isConnectionLost)
        XCTAssertEqual(rig.card.statusLine, .none, "waiting is drawn by the icon, not worded")
    }

    func testControlReturnThatSendsTheStartShowsRunningToo() {
        let rig = makeFeedbackCard()

        ctrlReturn(rig)

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1)
        XCTAssertEqual(rig.icon.display, .running)
        XCTAssertFalse(rig.icon.isEnabled)
        XCTAssertTrue(rig.card.isStartPending)
    }

    func testWhileTheStartIsWaitingEveryFurtherGestureSendsNothingAndOpensNoReview() {
        for byKey in [false, true] {
            let rig = makeFeedbackCard()
            if byKey { ctrlReturn(rig) } else { rig.commandClick() }
            XCTAssertEqual(rig.sent.frames.count, 1, "harness: one frame so far")

            for round in 1...2 {
                rig.commandClick()
                rig.shiftClick()
                rig.click([.command], clickCount: 2)
                ctrlReturn(rig)
                ctrlReturn(rig, isARepeat: true)
                plainReturn(rig)
                plainReturn(rig, isARepeat: true)

                let what = "round \(round), first run by \(byKey ? "\u{2303}Return" : "\u{2318}+click")"
                XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "\(what): one start in total")
                XCTAssertEqual(rig.sent.frames.count, 1, "\(what): nothing else went out: \(rig.sent.frames)")
                XCTAssertTrue(rig.log.reviews.isEmpty, "\(what): a review was opened")
                XCTAssertTrue(rig.log.menus.isEmpty, "\(what): a menu was shown")
                XCTAssertEqual(rig.icon.display, .running, what)
                XCTAssertTrue(rig.card.isStartPending, what)
                rig.advance(30)
            }
        }
    }

    func testTheDaemonStartingTheRunEndsRunning() {
        let rig = makeFeedbackCard()
        startRun(rig)
        XCTAssertEqual(rig.icon.display, .running, "harness")

        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)

        XCTAssertEqual(rig.icon.display, .normal)
        XCTAssertTrue(rig.icon.isEnabled)
        XCTAssertFalse(rig.card.isStartPending)
        XCTAssertFalse(rig.card.isConnectionLost)
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "the card never sent the start again")
    }

    func testTheControlReturnsToNormalOnlyAfterTheStartedFrameArrived() {
        let rig = makeFeedbackCard()
        startRun(rig)

        rig.advance(60)
        rig.card.refresh()
        rig.relayout()
        XCTAssertEqual(rig.icon.display, .running, "time passing and a redraw do not end it")
        XCTAssertFalse(rig.icon.isEnabled)

        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
        XCTAssertEqual(rig.icon.display, .normal, "the started frame does")
    }

    func testAStartedFrameForAnotherRequestDoesNotEndRunning() {
        let rig = makeFeedbackCard()
        startRun(rig)

        rig.runs.store.ingest(.started(rig.runs.runWire("run-other", tag: Fx.tag, requestId: "someone-elses-request")))

        XCTAssertEqual(rig.icon.display, .running)
        XCTAssertFalse(rig.icon.isEnabled)
        XCTAssertTrue(rig.card.isStartPending)
    }

    func testTheDaemonRefusingTheStartEndsRunningAndTheStatusLineHasThatCodesWords() throws {
        for code in CommandOfferFeedbackText.daemonCodes {
            let rig = makeFeedbackCard()
            let request = startRun(rig)
            XCTAssertEqual(rig.icon.display, .running, "harness: \(code)")

            rig.runs.daemonRefuses(requestId: request, code: code)

            XCTAssertEqual(rig.icon.display, .normal, code)
            XCTAssertTrue(rig.icon.isEnabled, code)
            XCTAssertFalse(rig.card.isStartPending, code)
            XCTAssertEqual(rig.card.statusLine, .daemonRefused(code: code), code)
            XCTAssertEqual(rig.card.statusText, CommandOfferFeedbackText.text(forDaemonCode: code), code)
            rig.relayout()
            XCTAssertTrue(rig.visibleTexts.contains(words(.daemonRefused(code: code))), "\(code): on screen: \(rig.visibleTexts)")
            XCTAssertTrue(try statusField(rig).isDescendant(of: try outcome(rig)), "\(code): in the outcome area")
            XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "\(code): never resent")
            XCTAssertTrue(rig.card.resultCardViews.isEmpty, "\(code): nothing ran")
        }
    }

    func testARefusalForAnotherRequestDoesNotEndRunning() {
        let rig = makeFeedbackCard()
        startRun(rig)

        rig.runs.daemonRefuses(requestId: "someone-elses-request", code: "offer_changed")

        XCTAssertEqual(rig.icon.display, .running)
        XCTAssertTrue(rig.card.isStartPending)
        XCTAssertEqual(rig.card.statusLine, .none)
    }

    func testAfterARefusalTheNextCommandClickIsAFreshRequest() throws {
        let rig = makeFeedbackCard()
        let first = startRun(rig)
        rig.runs.daemonRefuses(requestId: first, code: "offer_too_new")
        rig.advance(1.5)

        rig.commandClick()

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 2)
        XCTAssertNotEqual(rig.sent.cardOfferStarts.last?.clientRequestId, first)
        XCTAssertEqual(rig.icon.display, .running)
        XCTAssertEqual(rig.card.statusLine, .none, "the old reason is replaced by the new gesture")
    }

    // MARK: A connection lost while waiting

    // MARK: - A screenshot's painted areas do not change with a plain click

    // Mutation killed: painting the hint bubble's rectangle only while it is visible, or sizing it by its text.

    private func paintedRects(_ rig: OfferCardRig) throws -> [NSRect] {
        rig.relayout()
        return try ScreenshotRedaction.terminalTargets(in: rig.window).map(\.rect)
    }

    func testThePaintedAreasOfARunnableCardAreTheSameBeforeDuringAndAfterAPlainClickAndWithHover() throws {
        let rig = makeFeedbackCard()
        let before = try paintedRects(rig)
        XCTAssertTrue(rig.card.hintBubble.isHidden, "harness")
        XCTAssertGreaterThanOrEqual(before.count, 2, "the icon and the bubble are painted")

        try hover(rig)
        XCTAssertEqual(try paintedRects(rig), before, "hover changes no painted area")

        rig.click()
        XCTAssertFalse(rig.card.hintBubble.isHidden, "harness: the hint is showing")
        XCTAssertEqual(try paintedRects(rig), before, "during the hint")

        rig.card.endHint()
        XCTAssertEqual(try paintedRects(rig), before, "after the hint")
        try unhover(rig)
        XCTAssertEqual(try paintedRects(rig), before, "after hover ends")
    }

    func testTheHintBubbleKeepsOneSizeWhateverItSays() throws {
        let rig = makeFeedbackCard()
        let hidden = rig.card.hintBubble.frame.size
        rig.card.hintBubble.show("x")
        rig.relayout()
        XCTAssertEqual(rig.card.hintBubble.frame.size, hidden)
        rig.card.hintBubble.show(String(repeating: "wide ", count: 40))
        rig.relayout()
        XCTAssertEqual(rig.card.hintBubble.frame.size, hidden)
    }

    func testACardRebuiltForAnOfferWhoseStartWasLostStillRefusesACommandClickWithTheSameWords() {
        let rig = makeFeedbackCard()
        startRun(rig)
        rig.runs.store.connectionChanged(false)
        XCTAssertTrue(rig.card.isConnectionLost, "harness")

        // The transcript evicted the card and made a new one for the same offer.
        let rebuilt = makeRebuiltCard(of: rig)
        XCTAssertTrue(rebuilt.card.isConnectionLost)
        XCTAssertEqual(rebuilt.icon.display, .lost)
        XCTAssertEqual(rebuilt.card.statusText, "Connection lost; the command may have started.")
        rebuilt.advance(5)
        let starts = rebuilt.sent.cardOfferStarts.count
        rebuilt.commandClick()
        XCTAssertEqual(rebuilt.sent.cardOfferStarts.count, starts, "⌘-click sends nothing")
        XCTAssertEqual(rebuilt.card.statusLine, .refusal(.connectionLost))
        ctrlReturn(rebuilt)
        XCTAssertEqual(rebuilt.sent.cardOfferStarts.count, starts, "⌃Return sends nothing")
    }

    func testALostConnectionWhileWaitingShowsLostAndSaysTheCommandMayHaveStarted() throws {
        let rig = makeFeedbackCard()
        startRun(rig)

        rig.runs.store.connectionChanged(false)

        XCTAssertTrue(rig.card.isConnectionLost)
        XCTAssertEqual(rig.icon.display, .lost)
        XCTAssertEqual(rig.card.statusLine, .refusal(.connectionLost))
        XCTAssertEqual(rig.card.statusText, CommandOfferFeedbackText.text(for: .connectionLost))
        XCTAssertEqual(rig.card.statusText, "Connection lost; the command may have started.")
        rig.relayout()
        XCTAssertTrue(rig.visibleTexts.contains(words(.refusal(.connectionLost))), "on screen: \(rig.visibleTexts)")
        XCTAssertTrue(try statusField(rig).isDescendant(of: try outcome(rig)), "in the outcome area")
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1)
    }

    func testAfterAConnectionLossACommandClickOrControlReturnSendsNothingAndSaysTheSame() {
        let rig = makeFeedbackCard()
        startRun(rig)
        rig.runs.store.connectionChanged(false)
        rig.advance(5)

        rig.commandClick()
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "a ⌘+click sends nothing")
        XCTAssertEqual(rig.card.statusLine, .refusal(.connectionLost), "and says the same")
        XCTAssertEqual(rig.card.statusText, CommandOfferFeedbackText.text(for: .connectionLost))

        ctrlReturn(rig)
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "a ⌃Return sends nothing")
        XCTAssertEqual(rig.card.statusLine, .refusal(.connectionLost))
        XCTAssertTrue(rig.card.isConnectionLost)
        XCTAssertEqual(rig.icon.display, .lost)
        XCTAssertTrue(rig.log.reviews.isEmpty)
    }

    func testReconnectingDoesNotRunThatOfferAgainOnAGesture() {
        let rig = makeFeedbackCard()
        startRun(rig)
        rig.runs.store.connectionChanged(false)

        rig.runs.store.connectionChanged(true)
        rig.advance(5)
        rig.card.refresh()
        rig.commandClick()
        ctrlReturn(rig)

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "the command may have started: nothing re-enables a ⌘+click")
        XCTAssertTrue(rig.card.isConnectionLost)
    }

    func testAfterAConnectionLossShiftClickStillReviews() {
        let rig = makeFeedbackCard()
        startRun(rig)
        rig.runs.store.connectionChanged(false)

        rig.shiftClick()

        XCTAssertEqual(rig.log.reviews.count, 1, "the review stays possible")
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1)
    }

    func testShiftClickDoesNotReviewWhileTheStartIsWaiting() {
        let rig = makeFeedbackCard()
        startRun(rig)

        rig.shiftClick()
        plainReturn(rig)

        XCTAssertTrue(rig.log.reviews.isEmpty, "not while pending")
        XCTAssertEqual(rig.icon.display, .running)
    }

    func testALostConnectionWithNothingWaitingIsPlainlyNotConnected() {
        let rig = makeFeedbackCard()
        rig.runs.store.connectionChanged(false)

        XCTAssertFalse(rig.card.isConnectionLost, "no start was waiting")
        XCTAssertNotEqual(rig.icon.display, .lost)
        rig.commandClick()

        XCTAssertEqual(rig.card.statusLine, .refusal(.notConnected))
        XCTAssertFalse(rig.card.isConnectionLost)
        XCTAssertEqual(rig.sent.anyStartCount, 0)
    }

    func testALostConnectionAfterTheStartedFrameIsNotALostStart() {
        let rig = makeFeedbackCard()
        startRun(rig)
        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)

        rig.runs.store.connectionChanged(false)

        XCTAssertFalse(rig.card.isConnectionLost, "the daemon had answered")
        XCTAssertNotEqual(rig.icon.display, .lost)
        XCTAssertNotEqual(rig.icon.display, .running)
    }

    // MARK: Running is drawn only in the withheld icon

    // Mutation killed: a Running state readable by app-control (a spinner outside the withheld icon, a frame,
    // text or accessibility value that changes while waiting), or a card that grows or moves while waiting.

    func testRunningChangesNothingAppControlReadsAndNothingInTheLayout() throws {
        let rig = makeFeedbackCard()
        let points = probePoints(rig)
        rig.relayout()
        let before = try appControlReads(rig, points: points)
        let geometryBefore = try geometry(rig)
        let area = try outcome(rig)
        let outcomeBefore = (hidden: area.isHidden, frame: area.frame, texts: RunViews.allTexts(in: area))
        let qaBefore = try appControlReads(rig, points: points, allowsSynthetic: true)

        rig.commandClick()
        XCTAssertEqual(rig.icon.display, .running, "harness")
        rig.relayout()

        assertSameReads(before, try appControlReads(rig, points: points), "while running")
        try assertSameGeometry(rig, as: geometryBefore, "while running")
        XCTAssertEqual(area.isHidden, outcomeBefore.hidden, "the outcome area is as hidden as before")
        XCTAssertEqual(area.frame, outcomeBefore.frame)
        XCTAssertEqual(RunViews.allTexts(in: area), outcomeBefore.texts, "and says the same")
        XCTAssertEqual(rig.icon.toolTip, eligibleHint)
        XCTAssertTrue(RunViews.isVisible(rig.icon), "the icon is still there")
        XCTAssertNotEqual(try appControlReads(rig, points: points, allowsSynthetic: true), qaBefore,
                          "harness: a QA build, which may read the icon's insides, does see the spinner")
    }

    func testTheSpinnerLivesInsideTheRunIconAndNowhereElseOnTheCard() {
        let rig = makeFeedbackCard(reduceMotion: false)
        let outsideBefore = RunViews.all(in: rig.card).filter { !$0.isDescendant(of: rig.icon) && $0 !== rig.icon }.count

        rig.commandClick()
        rig.relayout()

        XCTAssertTrue(rig.icon.showsSpinner)
        let outsideAfter = RunViews.all(in: rig.card).filter { !$0.isDescendant(of: rig.icon) && $0 !== rig.icon }.count
        XCTAssertEqual(outsideAfter, outsideBefore, "no view outside the icon was added to show the spinner")
        let indicators = RunViews.all(in: rig.card).filter { $0 is NSProgressIndicator }
        XCTAssertTrue(indicators.allSatisfy { $0.isDescendant(of: rig.icon) }, "a progress indicator is only inside the icon")
    }

    func testTheIconAndTheOutcomeAreaAreScreenshotTargetsAfterARun() throws {
        let rig = makeFeedbackCard()
        rig.commandClick()
        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
        rig.commandClick()                        // refused: already run, so the outcome area has its status
        rig.relayout()
        let area = try outcome(rig)
        XCTAssertTrue(RunViews.isVisible(area), "harness: the outcome area is showing")

        let targets = try ScreenshotRedaction.terminalTargets(in: rig.window)

        for view in [rig.icon, area] as [NSView] {
            let rect = view.convert(view.bounds, to: nil).standardized
            let target = targets.first { abs($0.rect.minX - rect.minX) < 0.5 && abs($0.rect.minY - rect.minY) < 0.5
                && abs($0.rect.width - rect.width) < 0.5 && abs($0.rect.height - rect.height) < 0.5 }
            XCTAssertNotNil(target, "\(type(of: view)) is painted over")
            XCTAssertEqual(target?.label, hiddenText)
        }
    }

    // MARK: - Reduce Motion

    // Mutation killed: an animation or a spinner that ignores the system's Reduce Motion setting; a Running state
    // that has no spinner when motion is allowed.

    private func assertNoAnimation(_ rig: OfferCardRig, _ what: String, file: StaticString = #filePath,
                                   line: UInt = #line) {
        let keys = rig.icon.layer?.animationKeys() ?? []
        XCTAssertTrue(keys.isEmpty, "\(what): the icon's layer is animating: \(keys)", file: file, line: line)
    }

    func testWithReduceMotionNoStateAnimatesTheIconAndRunningShowsNoSpinner() throws {
        let rig = makeFeedbackCard(reduceMotion: true)
        assertNoAnimation(rig, "at rest")
        XCTAssertFalse(rig.icon.showsSpinner, "at rest")

        try hover(rig)
        assertNoAnimation(rig, "hovered")
        try unhover(rig)

        rig.click()
        XCTAssertEqual(rig.icon.display, .acknowledged, "harness: the click is still acknowledged")
        assertNoAnimation(rig, "acknowledged")
        rig.card.endHint()
        assertNoAnimation(rig, "after the hint")

        rig.down([.command])
        XCTAssertEqual(rig.icon.display, .pressed, "harness")
        assertNoAnimation(rig, "pressed")
        rig.up([.command])
        XCTAssertEqual(rig.icon.display, .running, "harness")
        XCTAssertFalse(rig.icon.showsSpinner, "running with Reduce Motion: a still glyph")
        assertNoAnimation(rig, "running")
        rig.relayout()
        spin(0.05)
        assertNoAnimation(rig, "running, a moment later")
        XCTAssertFalse(rig.icon.showsSpinner)

        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
        assertNoAnimation(rig, "started")
    }

    func testWithReduceMotionALostConnectionIsStillAndANoMotionCardStillRunsOnce() {
        let rig = makeFeedbackCard(reduceMotion: true)
        startRun(rig)

        rig.runs.store.connectionChanged(false)

        XCTAssertEqual(rig.icon.display, .lost)
        assertNoAnimation(rig, "lost")
        XCTAssertFalse(rig.icon.showsSpinner)
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1)
    }

    func testWithoutReduceMotionRunningShowsASpinnerThatGoesWhenTheRunStarted() {
        let rig = makeFeedbackCard(reduceMotion: false)
        XCTAssertFalse(rig.icon.showsSpinner, "at rest")
        rig.click()
        XCTAssertFalse(rig.icon.showsSpinner, "acknowledged")
        rig.card.endHint()

        rig.commandClick()

        XCTAssertEqual(rig.icon.display, .running)
        XCTAssertTrue(rig.icon.showsSpinner, "running shows a spinner when motion is allowed")

        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)

        XCTAssertFalse(rig.icon.showsSpinner, "and it is gone once the run started")
    }

    func testTheSpinnerGoesWhenTheDaemonRefusesAndWhenTheConnectionIsLost() {
        let refused = makeFeedbackCard(reduceMotion: false)
        let request = startRun(refused)
        XCTAssertTrue(refused.icon.showsSpinner, "harness")
        refused.runs.daemonRefuses(requestId: request, code: "offer_changed")
        XCTAssertFalse(refused.icon.showsSpinner)

        let lost = makeFeedbackCard(reduceMotion: false)
        startRun(lost)
        XCTAssertTrue(lost.icon.showsSpinner, "harness")
        lost.runs.store.connectionChanged(false)
        XCTAssertFalse(lost.icon.showsSpinner)
    }

    // MARK: - Layout

    // Mutation killed: a hint, pressed or running state that moves or resizes anything (the card's frame, the
    // icon, the command text) or breaks a constraint.

    func testNoStateOfTheRunControlChangesTheCardsSizeOrMovesAnything() throws {
        let rig = makeFeedbackCard()
        let rest = try geometry(rig)

        rig.click()
        try assertSameGeometry(rig, as: rest, "after a plain click")
        rig.card.endHint()
        try assertSameGeometry(rig, as: rest, "after the hint ended")
        try hover(rig)
        try assertSameGeometry(rig, as: rest, "hovered")
        try unhover(rig)
        // The guard's reason is a line of text: a restarted guard would add it to a pressed card, and then
        // the card grows. Say what restarted it, if something did.
        XCTAssertEqual(rig.guardRestartCauses, [.cameIntoView], "harness: nothing restarted the guard since the card appeared")
        rig.down([.command])
        try assertSameGeometry(rig, as: rest, "pressed")
        rig.up([.command])
        try assertSameGeometry(rig, as: rest, "running")
    }

    func testAnOverTheLimitCardAlsoKeepsItsSizeThroughTheHint() throws {
        let rig = tooLongCard()
        let rest = try geometry(rig)

        rig.click()
        try assertSameGeometry(rig, as: rest, "with the hint showing")
        try clickCommandText(rig)
        try assertSameGeometry(rig, as: rest, "after a click on the text too")
    }

    func testTheNewStatesRaiseNoAutoLayoutConflicts() {
        let rig = makeFeedbackCard()
        let report = standardError {
            rig.click()
            rig.relayout()
            try? clickCommandText(rig)
            rig.relayout()
            rig.card.endHint()
            rig.relayout()
            rig.down([.command])
            rig.relayout()
            rig.up([.command])
            rig.relayout()
            rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
            rig.relayout()
            rig.commandClick()
            rig.relayout()
            rig.runs.store.connectionChanged(false)
            rig.relayout()
        }
        if ProcessInfo.processInfo.environment["OS_ACTIVITY_DT_MODE"] != nil {
            XCTAssertFalse(report.contains("Unable to simultaneously satisfy constraints"), report)
        }
        for view in [rig.card, rig.icon, rig.card.hintBubble] as [NSView] {
            XCTAssertFalse(view.hasAmbiguousLayout, "\(type(of: view)) has an ambiguous layout")
        }
        XCTAssertEqual(rig.icon.frame.width, CommandRunIconView.side, accuracy: 0.5, "the icon keeps its size")
        XCTAssertEqual(rig.icon.frame.height, CommandRunIconView.side, accuracy: 0.5)
    }

    // MARK: - 3. Refusals

    // Mutation killed: a refusal that sends or opens something; a reason shown nowhere, shown outside the
    // withheld outcome area, or shared by two causes; a refusal that is typed one way and worded another.

    private let gestures: [(name: String, runsNow: Bool, act: (OfferCardRig) -> Void)] = [
        ("Shift+click", false, { $0.shiftClick() }),
        ("\u{2318}+click", true, { $0.commandClick() }),
        ("\u{2303}Return", true, { $0.card.keyDown(with: $0.key(36, "\r", [.control])) }),
        ("Return", false, { $0.card.keyDown(with: $0.key(36, "\r")) }),
        ("Space", false, { $0.card.keyDown(with: $0.key(49, " ")) }),
    ]

    func testTheGuardRefusesEveryGestureInTheFirstSecondAndTheStatusLineSaysWhy() throws {
        for gesture in gestures {
            let rig = makeFeedbackCard(settle: false)
            rig.setClock(secondsAfterAppearance: 0.3)

            gesture.act(rig)

            rig.assertNothingHappened("for \(gesture.name) in the first second")
            try assertRefusedOnTheCard(rig, .refusal(.guardNotPassed), gesture.name)
            XCTAssertEqual(rig.card.statusText, "Just appeared: try again in a moment", gesture.name)
            XCTAssertTrue(rig.sent.refusalReports.isEmpty, "\(gesture.name): waiting out the guard is not reported as a refusal")
            XCTAssertFalse(rig.card.isStartPending, gesture.name)
            XCTAssertEqual(rig.icon.display, .normal, gesture.name)
        }
    }

    func testTheGuardsReasonIsReplacedByTheNextGestureThatPassesTheGuard() {
        for gesture in gestures {
            let rig = makeFeedbackCard(settle: false)
            rig.setClock(secondsAfterAppearance: 0.3)
            gesture.act(rig)
            XCTAssertEqual(rig.card.statusLine, .refusal(.guardNotPassed), "harness: \(gesture.name)")

            rig.advance(1.5)
            gesture.act(rig)

            XCTAssertEqual(rig.card.statusLine, .none, "\(gesture.name): the reason is gone once the gesture passed")
            XCTAssertEqual(rig.card.statusText, "", gesture.name)
            if gesture.runsNow {
                XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "\(gesture.name) runs once the guard has passed")
            } else {
                XCTAssertEqual(rig.log.reviews.count, 1, "\(gesture.name) opens the review once the guard has passed")
            }
        }
    }

    func testTheGuardsReasonClearsOnARefreshOnceTheClockHasPassedTheGuard() throws {
        let rig = makeFeedbackCard(settle: false)
        rig.setClock(secondsAfterAppearance: 0.3)
        rig.commandClick()
        XCTAssertEqual(rig.card.statusLine, .refusal(.guardNotPassed), "harness")

        rig.card.refresh()
        XCTAssertEqual(rig.card.statusLine, .refusal(.guardNotPassed), "a refresh inside the guard keeps it")

        rig.advance(1.5)
        rig.card.refresh()
        rig.relayout()

        XCTAssertEqual(rig.card.statusLine, .none)
        XCTAssertEqual(rig.card.statusText, "")
        XCTAssertFalse(RunViews.isVisible(try statusField(rig)), "and nothing is drawn")
    }

    func testASyntheticGestureInTheFirstSecondLeavesTheStatusLineEmpty() {
        let rig = makeFeedbackCard(settle: false)
        rig.setClock(secondsAfterAppearance: 0.3)

        rig.asAppControl { rig.commandClick() }

        XCTAssertEqual(rig.card.statusLine, .none, "never a person's click, so no reason is shown for it")
        XCTAssertEqual(rig.sent.anyStartCount, 0)
    }

    private func halfClippedCard() -> OfferCardRig {
        let command = Fx.lines(6)
        let rig = makeFeedbackCard(offers: [Fx.offer(command: command)], call: Fx.call(command: command), settle: false,
                                   scroll: OfferCardScroll(viewport: 800, documentHeight: 2000, cardTop: 20))
        rig.setViewportHeight(rig.iconFrameInDocument.maxY + 6)
        rig.advance(CommandOfferStore.renderGuardInterval)
        return rig
    }

    func testACommandCutOffByTheScrollViewIsRefusedAsNotWhollyOnScreen() throws {
        let click = halfClippedCard()
        click.commandClick()
        try assertRefusedOnTheCard(click, .refusal(.notWhollyOnScreen), "⌘+click on a cut-off command")
        XCTAssertEqual(click.card.statusText, "Scroll the whole command into view to run it, or Shift+click to review.")
        XCTAssertTrue(click.sent.refusalReports.isEmpty, "the card's own rule, not a refused gesture")

        let key = halfClippedCard()
        ctrlReturn(key)
        try assertRefusedOnTheCard(key, .refusal(.notWhollyOnScreen), "⌃Return on a cut-off command")
    }

    /// A button, as the transcript's jump-to-bottom button is, over `rect` (in the command text's coordinates).
    @discardableResult
    private func cover(_ rig: OfferCardRig, _ rect: NSRect) throws -> NSButton {
        let field = try commandField(rig)
        let host = try XCTUnwrap(rig.card.superview)
        let button = NSButton(frame: field.convert(rect, to: host))
        button.title = "Jump"
        host.addSubview(button, positioned: .above, relativeTo: nil)
        return button
    }

    func testAViewOverTheCommandTextIsRefusedAsCoveredWhichIsNotTheSameAsNotOnScreen() throws {
        XCTAssertNotEqual(CommandOfferFeedbackText.text(for: .covered), CommandOfferFeedbackText.text(for: .notWhollyOnScreen))
        for by in ["\u{2318}+click", "\u{2303}Return"] {
            let rig = makeFeedbackCard()
            let overlay = try cover(rig, try commandField(rig).bounds)

            if by == "\u{2318}+click" { rig.commandClick() } else { ctrlReturn(rig) }

            try assertRefusedOnTheCard(rig, .refusal(.covered), "\(by) with a view over the command")
            XCTAssertNotEqual(rig.card.statusLine, .refusal(.notWhollyOnScreen), by)
            XCTAssertTrue(rig.sent.frames.isEmpty, "\(by): \(rig.sent.frames)")

            overlay.removeFromSuperview()
            rig.advance(1.5)
            if by == "\u{2318}+click" { rig.commandClick() } else { ctrlReturn(rig) }
            XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "\(by): with the view gone it runs")
            XCTAssertEqual(rig.card.statusLine, .none, by)
        }
    }

    func testAShiftClickStillReviewsWhileSomethingCoversTheCommand() throws {
        let rig = makeFeedbackCard()
        try cover(rig, try commandField(rig).bounds)

        rig.shiftClick()

        XCTAssertEqual(rig.log.reviews.count, 1)
        XCTAssertEqual(rig.sent.anyStartCount, 0)
    }

    func testControlReturnOnAnOfferThatIsNoLongerLiveIsRefusedAsNotLive() throws {
        for state in [CommandOfferState.expired, .replaced, .expiredSession] {
            let rig = makeFeedbackCard()
            rig.ingest([Fx.offer(state: state)])
            rig.advance(1.5)

            ctrlReturn(rig)

            try assertRefusedOnTheCard(rig, .refusal(.notLive), "\(state)")
            XCTAssertTrue(rig.sent.frames.isEmpty, "\(state): \(rig.sent.frames)")
        }
    }

    func testControlReturnWithOffersSwitchedOffIsRefusedAsDisabled() throws {
        let rig = makeFeedbackCard()
        rig.offers.setEnabled(false)
        rig.relayout()
        rig.advance(1.5)

        ctrlReturn(rig)

        try assertRefusedOnTheCard(rig, .refusal(.disabled), "offers switched off")
        XCTAssertTrue(rig.sent.frames.isEmpty)
    }

    func testControlReturnAgainstAnOlderDaemonIsRefusedAsOlderDaemon() throws {
        let rig = makeFeedbackCard(advertised: false)
        rig.advance(1.5)

        ctrlReturn(rig)

        try assertRefusedOnTheCard(rig, .refusal(.olderDaemon), "a daemon that does not advertise offers")
        XCTAssertTrue(rig.sent.frames.isEmpty)
    }

    func testNotConnectedIsRefusedForACommandClickAndControlReturn() throws {
        for by in ["\u{2318}+click", "\u{2303}Return"] {
            let rig = makeFeedbackCard()
            rig.runs.store.connectionChanged(false)

            if by == "\u{2318}+click" { rig.commandClick() } else { ctrlReturn(rig) }

            try assertRefusedOnTheCard(rig, .refusal(.notConnected), by)
            XCTAssertEqual(rig.card.statusText, "Not connected", by)
            XCTAssertTrue(rig.sent.frames.isEmpty, "\(by): \(rig.sent.frames)")
        }
    }

    func testACommandThatNeedsReviewIsRefusedWithTheRulesOwnReason() throws {
        let hidden = "echo \u{202E}hi"
        let tooLongLine = CardTextMetrics.line(201)
        let wide = CardTextMetrics.line(40)
        let cases: [(name: String, rig: OfferCardRig, reason: String)] = [
            ("seven lines", tooLongCard(), CommandOfferRules.tooLongReason),
            ("a line of 201 characters", makeFeedbackCard(offers: [Fx.offer(command: tooLongLine)], call: Fx.call(command: tooLongLine)),
             CommandOfferRules.tooLongReason),
            ("a hidden character", makeFeedbackCard(offers: [Fx.offer(command: hidden)], call: Fx.call(command: hidden)),
             CommandOfferRules.hiddenCharactersReason),
            ("a line wider than the card", makeFeedbackCard(offers: [Fx.offer(command: wide)], call: Fx.call(command: wide),
                                                            width: CardTextMetrics.cardWidth(fitting: 20)),
             CommandOfferRules.tooWideReason),
        ]
        for c in cases {
            c.rig.commandClick()
            try assertRefusedOnTheCard(c.rig, .reviewFirst(reason: c.reason), "\(c.name) by ⌘+click")
            XCTAssertEqual(c.rig.card.statusText, c.reason, c.name)
            XCTAssertTrue(c.rig.sent.frames.isEmpty, "\(c.name): \(c.rig.sent.frames)")
        }
        let key = tooLongCard()
        ctrlReturn(key)
        try assertRefusedOnTheCard(key, .reviewFirst(reason: CommandOfferRules.tooLongReason), "seven lines by ⌃Return")
    }

    func testAnOfferWhoseTextChangedBetweenMouseDownAndMouseUpIsRefusedAndNothingIsSent() throws {
        let rig = makeFeedbackCard()

        rig.down([.command])
        rig.ingest([Fx.offer(command: "make deploy", id: "offer-new")])
        XCTAssertEqual(rig.card.commandText, "make deploy", "harness: the card now shows the new text")
        rig.up([.command])

        try assertRefusedOnTheCard(rig, .refusal(.changedSinceShown), "the text changed under the pointer")
        XCTAssertTrue(rig.sent.frames.isEmpty, "nothing was sent: \(rig.sent.frames)")
        XCTAssertEqual(rig.icon.display, .normal)
        XCTAssertTrue(rig.icon.isEnabled)
        XCTAssertFalse(rig.card.isStartPending)

        rig.advance(1.5)
        rig.commandClick()
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "the next gesture acts on what is shown now")
        XCTAssertEqual(rig.sent.cardOfferStarts.last?.offerId, "offer-new")
        XCTAssertEqual(rig.sent.cardOfferStarts.last?.sha256, Fx.sha256("make deploy"))
        XCTAssertEqual(rig.card.statusLine, .none)
    }

    func testARefusalIsReplacedByTheNextGestureThatSucceeds() {
        let review = tooLongCard()
        review.commandClick()
        XCTAssertEqual(review.card.statusLine, .reviewFirst(reason: CommandOfferRules.tooLongReason), "harness")
        review.shiftClick()
        XCTAssertEqual(review.log.reviews.count, 1, "harness")
        XCTAssertEqual(review.card.statusLine, .none, "a review that opened clears the old reason")

        let offline = makeFeedbackCard()
        offline.runs.store.connectionChanged(false)
        offline.commandClick()
        XCTAssertEqual(offline.card.statusLine, .refusal(.notConnected), "harness")
        offline.runs.store.connectionChanged(true)
        offline.advance(1.5)
        offline.commandClick()
        XCTAssertEqual(offline.sent.cardOfferStarts.count, 1, "harness: it ran")
        XCTAssertEqual(offline.card.statusLine, .none, "a run that was sent clears the old reason")
    }

    func testARefusalIsReplacedByTheNextRefusalForAnotherCause() {
        let rig = makeFeedbackCard()
        rig.runs.store.connectionChanged(false)
        rig.commandClick()
        XCTAssertEqual(rig.card.statusLine, .refusal(.notConnected), "harness")

        rig.runs.store.connectionChanged(true)
        rig.offers.setEnabled(false)
        rig.relayout()
        rig.advance(1.5)
        ctrlReturn(rig)

        XCTAssertEqual(rig.card.statusLine, .refusal(.disabled), "the new cause replaces the old one")
        XCTAssertEqual(rig.card.statusText, CommandOfferFeedbackText.text(for: .disabled))
    }

    // MARK: Refusals are not readable by app-control

    // Mutation killed: a refusal, a ran-text or a lost-connection note drawn where app-control can read it.

    func testNoRefusalOrRanTextIsReadableByAppControlButAQABuildReadsThem() throws {
        typealias Scenario = (name: String, make: () throws -> (OfferCardRig, String))
        let scenarios: [Scenario] = [
            ("already run", {
                let rig = self.makeFeedbackCard()
                self.startRun(rig)
                rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
                rig.advance(1.5)
                rig.commandClick()
                return (rig, CommandOfferFeedbackText.text(for: .alreadyRun))
            }),
            ("connection lost", {
                let rig = self.makeFeedbackCard()
                self.startRun(rig)
                rig.runs.store.connectionChanged(false)
                return (rig, CommandOfferFeedbackText.text(for: .connectionLost))
            }),
            ("covered", {
                let rig = self.makeFeedbackCard()
                try self.cover(rig, try self.commandField(rig).bounds)
                rig.commandClick()
                return (rig, CommandOfferFeedbackText.text(for: .covered))
            }),
            ("not connected", {
                let rig = self.makeFeedbackCard()
                rig.runs.store.connectionChanged(false)
                rig.commandClick()
                return (rig, CommandOfferFeedbackText.text(for: .notConnected))
            }),
            ("daemon refused", {
                let rig = self.makeFeedbackCard()
                let request = self.startRun(rig)
                rig.runs.daemonRefuses(requestId: request, code: "offer_too_new")
                return (rig, CommandOfferFeedbackText.text(forDaemonCode: "offer_too_new") ?? "<none>")
            }),
            ("not live", {
                let rig = self.makeFeedbackCard()
                rig.ingest([Fx.offer(state: .expired)])
                rig.advance(1.5)
                self.ctrlReturn(rig)
                return (rig, CommandOfferFeedbackText.text(for: .notLive))
            }),
        ]
        for scenario in scenarios {
            let (rig, text) = try scenario.make()
            rig.relayout()
            XCTAssertFalse(text.isEmpty, "harness: \(scenario.name)")
            let points = probePoints(rig)

            let real = try appControlReads(rig, points: points)
            let qa = try appControlReads(rig, points: points, allowsSynthetic: true)

            XCTAssertFalse(real.contains(text), "\(scenario.name): app-control reads \(text.debugDescription)")
            XCTAssertTrue(qa.contains(text), "\(scenario.name): harness: a QA build reads the status line")
            XCTAssertTrue(rig.visibleTexts.contains(text), "\(scenario.name): and a person sees it: \(rig.visibleTexts)")
        }
    }

    // MARK: - 4. Already run

    // Mutation killed: ⌘+click or ⌃Return allowed on an already-run offer; a review that is blocked after a run; a
    // run that blocks another card's offer; a ran-text outside the withheld outcome area, or one that follows the
    // wall clock instead of the injected one.

    private func ranTextField(_ rig: OfferCardRig) -> NSTextField? {
        guard let text = rig.card.ranText else { return nil }
        return RunViews.all(in: rig.card).compactMap { $0 as? NSTextField }.first { $0.stringValue == text }
    }

    func testAnOfferNobodyRanHasNoRanText() {
        let rig = makeFeedbackCard()

        XCTAssertNil(rig.card.ranText)
        XCTAssertTrue(rig.sent.frames.isEmpty)
    }

    func testOnceTheDaemonStartedTheRunTheCardSaysItRanInsideTheOutcomeArea() throws {
        let rig = makeFeedbackCard()
        startRun(rig)
        XCTAssertNil(rig.card.ranText, "not before the started frame")

        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
        rig.relayout()

        let text = try XCTUnwrap(rig.card.ranText)
        XCTAssertTrue(text.hasPrefix("Run "), text)
        let field = try XCTUnwrap(ranTextField(rig), "the text is drawn: \(rig.visibleTexts)")
        XCTAssertTrue(RunViews.isVisible(field))
        XCTAssertTrue(field.isDescendant(of: try outcome(rig)), "inside the outcome area, so withheld from app-control")
    }

    func testTheRanTextFollowsTheInjectedClock() throws {
        let rig = makeFeedbackCard()
        startRun(rig)
        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
        let soon = try XCTUnwrap(rig.card.ranText)

        rig.advance(120)
        rig.card.refresh()
        let minutes = try XCTUnwrap(rig.card.ranText)
        rig.advance(7200)
        rig.card.refresh()
        let hours = try XCTUnwrap(rig.card.ranText)

        for text in [soon, minutes, hours] { XCTAssertTrue(text.hasPrefix("Run "), text) }
        XCTAssertNotEqual(soon, minutes, "two minutes later it says so")
        XCTAssertNotEqual(minutes, hours, "and hours later")
    }

    func testTheRanTextIsNotReadableByAppControlButAQABuildReadsIt() throws {
        let rig = makeFeedbackCard()
        startRun(rig)
        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
        rig.relayout()
        let text = try XCTUnwrap(rig.card.ranText)
        let points = probePoints(rig)

        XCTAssertFalse(try appControlReads(rig, points: points).contains(text), "app-control reads the ran text")
        XCTAssertTrue(try appControlReads(rig, points: points, allowsSynthetic: true).contains(text), "harness: QA reads it")
        let field = try XCTUnwrap(ranTextField(rig))
        XCTAssertTrue(AppControlAX.isWithheld(field, allowsSynthetic: false))
        XCTAssertNil(AppControlAX.text(of: field, allowsSynthetic: false))
        XCTAssertTrue(AppControlAX.matches(text.lowercased(), in: rig.window, allowsSynthetic: false).isEmpty, "find does not see it")
        XCTAssertFalse(AppControlAX.matches(text.lowercased(), in: rig.window, allowsSynthetic: true).isEmpty, "harness: QA's find does")
    }

    func testACommandClickOrControlReturnOnAnOfferAlreadyRunSendsNothingAndSaysAlreadyRun() throws {
        for by in ["\u{2318}+click", "\u{2303}Return"] {
            let rig = makeFeedbackCard()
            startRun(rig)
            rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
            rig.advance(1.5)
            XCTAssertEqual(rig.icon.display, .normal, "harness")

            if by == "\u{2318}+click" { rig.commandClick() } else { ctrlReturn(rig) }

            XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "\(by): nothing more was sent")
            XCTAssertEqual(rig.sent.frames.count, 1, "\(by): no other frame either: \(rig.sent.frames)")
            XCTAssertEqual(rig.card.statusLine, .refusal(.alreadyRun), by)
            XCTAssertEqual(rig.card.statusText, "Already run: Shift-click to review and run it again", by)
            XCTAssertTrue(rig.log.reviews.isEmpty, "\(by): no review opened")
            XCTAssertEqual(rig.icon.display, .normal, "\(by): refused, so nothing is running")
            XCTAssertTrue(rig.icon.isEnabled, by)
            XCTAssertFalse(rig.card.isStartPending, by)
            rig.relayout()
            XCTAssertTrue(try statusField(rig).isDescendant(of: try outcome(rig)), "\(by): in the outcome area")
        }
    }

    func testAFinishedRunStillCountsAsRun() {
        let rig = makeFeedbackCard()
        startRun(rig)
        rig.runs.daemonStartsLastOfferRequest(runId: "run-1", script: Fx.command)
        rig.runs.daemonFinishes("run-1")
        rig.advance(1.5)

        rig.commandClick()

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1)
        XCTAssertEqual(rig.card.statusLine, .refusal(.alreadyRun))
    }

    func testShiftClickOnAnAlreadyRunOfferStillOpensTheReviewAndItsRunIsUnaffected() throws {
        let rig = makeFeedbackCard()
        startRun(rig)
        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
        rig.advance(1.5)

        rig.shiftClick()

        XCTAssertEqual(rig.log.reviews.count, 1, "the review opens")
        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1, "and sends nothing by itself")
        let review = try XCTUnwrap(rig.log.reviews.first)
        let sheet = makeSheet(rig.runs, focusName: "Billing", cwd: review.cwd, initialText: review.command,
                              source: .offered(agent: review.agent, focus: "Billing"), offer: review, tag: review.tag)

        sheet.sheet.performRun(event: RunEvents.human(in: sheet.window))

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 2, "the review's Run runs it again")
        XCTAssertEqual(rig.sent.cardOfferStarts.last?.gesture, .shiftReview)
        XCTAssertEqual(rig.sent.cardOfferStarts.last?.offerId, Fx.offerId)
    }

    func testAFreshOfferStillRunsOnceByCommandClick() {
        let rig = makeFeedbackCard()

        rig.commandClick()

        XCTAssertEqual(rig.sent.cardOfferStarts.count, 1)
        XCTAssertEqual(rig.sent.cardOfferStarts.first?.gesture, .cmdRun)
        XCTAssertEqual(rig.card.statusLine, .none)
    }

    func testAnotherCardsOfferIsNotBlockedByThisCardsRun() {
        let two = [Fx.offer(), Fx.offer(command: "git diff --stat", id: "offer-2", toolUseId: "toolu_2")]
        let first = makeOfferCard(offers: two, call: Fx.call(), settle: true)
        let second = makeOfferCard(offers: two, call: Fx.call(toolUseId: "toolu_2", command: "git diff --stat"), sharing: first)

        first.commandClick()
        first.runs.daemonStartsLastOfferRequest(script: Fx.command)
        first.advance(1.5)
        second.commandClick()

        XCTAssertEqual(first.sent.cardOfferStarts.count, 2, "the second card's offer ran")
        XCTAssertEqual(first.sent.cardOfferStarts.last?.offerId, "offer-2")
        XCTAssertNil(second.card.ranText, "and this card has not run")
        XCTAssertEqual(second.card.statusLine, .none)
    }

    func testTheRunControlIsEnabledAgainAfterTheStartedFrameEvenForAnAlreadyRunCard() {
        let rig = makeFeedbackCard()
        startRun(rig)
        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)

        XCTAssertTrue(rig.icon.isEnabled, "enabled, so a Shift-click reaches the card")
        XCTAssertEqual(rig.icon.display, .normal)
        rig.advance(1.5)
        rig.shiftClick()
        XCTAssertEqual(rig.log.reviews.count, 1)
    }
}
