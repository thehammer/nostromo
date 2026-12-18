import XCTest
import AppKit
import NostromoKit

// Behavioural spec for Fred's Slack Mark read (job S1f).
//
// Two layers. The wire: `slack_mark_read` and `slack_conversation_request` match the daemon's goldens and, like
// every Slack verb, go out only with the connection's own operator nonce. The view: Mark read changes Slack's
// read cursor, so it is a person's press only (the button or ⌘⇧M), it marks exactly what the daemon said was
// shown, opening a conversation never marks anything, and the words after a refusal say what happened. A
// thread's read state is kept in Fred only, and the view says so.

// MARK: - The wire

final class FredSlackMarkReadWireTests: XCTestCase {

    private var daemon: FakeDaemon!
    private var client: NostromodClient?

    override func tearDown() {
        client = nil      // the client reconnects only while it is alive
        daemon?.stop()
        daemon = nil
        super.tearDown()
    }

    private func connectClient(to scripts: [FakeDaemon.Script]) throws -> NostromodClient {
        daemon = FakeDaemon(scripts: scripts)
        try daemon.start()
        let c = NostromodClient(socketPath: daemon.path)
        client = c
        c.start()
        return c
    }

    private func waitUntil(_ seconds: TimeInterval, _ condition: () -> Bool) -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline {
            if condition() { return true }
            Thread.sleep(forTimeInterval: 0.02)
        }
        return condition()
    }

    private func frames(connection i: Int, _ type: String) -> [[String: Any]] {
        daemon.frames(connection: i, ofType: type).map(\.json)
    }

    private func waitForWelcome(connection i: Int, _ c: NostromodClient, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(waitUntil(10) { self.daemon.connectionCount > i && c.connected.value },
                      "connection \(i) never completed its handshake", file: file, line: line)
    }

    private func waitForFrame(_ type: String, connection i: Int, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(waitUntil(5) { !self.frames(connection: i, type).isEmpty }, "\(type) never reached the daemon",
                      file: file, line: line)
    }

    /// A frame written after the verbs on the same socket arrives after them: if a verb is not here by then, it was not sent.
    private func probe(connection i: Int, _ c: NostromodClient) {
        c.decisionAnswer(requestId: "req-probe", choiceId: "deny")
        XCTAssertTrue(waitUntil(5) { !self.frames(connection: i, "decision_answer").isEmpty }, "the probe never arrived")
    }

    private func encoded<T: Encodable>(_ value: T) throws -> NSDictionary {
        try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(value)) as? NSDictionary)
    }

    // MARK: Goldens

    func testTheMarkReadRequestsMatchTheGolden() throws {
        let golden = try SlackTestFixtures.fixtureObjects("client-slack-mark-read.json")
        let conversation = SlackMarkReadRequest(requestId: "req-mark-1", conversation: "C0GENERAL", threadTs: nil,
                                                upToTs: "1796914500.000100", operatorNonce: "nonce-FAKE-0000")
        let thread = SlackMarkReadRequest(requestId: "req-mark-2", conversation: "C0GENERAL",
                                          threadTs: "1796914500.000100", upToTs: "1796914620.000100", operatorNonce: nil)

        XCTAssertEqual(try encoded(conversation), golden[0] as NSDictionary)
        XCTAssertEqual(try encoded(thread), golden[1] as NSDictionary)
    }

    func testTheConversationRequestsMatchTheGolden() throws {
        let golden = try SlackTestFixtures.fixtureObjects("client-slack-conversation-request.json")
        let newest = SlackConversationRequest(requestId: "req-conversation-1", conversation: "C0GENERAL",
                                              operatorNonce: "nonce-FAKE-0000")
        let older = SlackConversationRequest(requestId: "req-conversation-2", conversation: "C0GENERAL",
                                             threadTs: "1796914500.000100", before: "1796914700.000100", limit: 20)

        XCTAssertEqual(try encoded(newest), golden[0] as NSDictionary)
        XCTAssertEqual(try encoded(older), golden[1] as NSDictionary)
    }

    func testTheRequestedPageSizeIsKeptBetweenOneAndTheMaximum() throws {
        func limit(_ n: Int) throws -> Int? {
            try encoded(SlackConversationRequest(requestId: "r", conversation: "C0GENERAL", limit: n))["limit"] as? Int
        }
        XCTAssertEqual(try limit(10_000), SlackConversationRequest.maxLimit)
        XCTAssertEqual(try limit(0), 1)
        XCTAssertEqual(try limit(-5), 1)
        XCTAssertEqual(try limit(20), 20)
        XCTAssertEqual(SlackConversationRequest.maxLimit, 50)
    }

    // MARK: The nonce

    func testSlackMarkReadEchoesTheNonceFromTheWelcome() throws {
        let c = try connectClient(to: [.init(features: nil, operatorNonce: "nonce-M1")])
        waitForWelcome(connection: 0, c)

        XCTAssertTrue(c.slackMarkRead(requestId: "req-m", conversation: "C0GENERAL", threadTs: nil,
                                      upToTs: "1796914500.000100"))
        waitForFrame("slack_mark_read", connection: 0)

        let frame = try XCTUnwrap(frames(connection: 0, "slack_mark_read").first)
        XCTAssertEqual(frame["request_id"] as? String, "req-m")
        XCTAssertEqual(frame["conversation"] as? String, "C0GENERAL")
        XCTAssertEqual(frame["up_to_ts"] as? String, "1796914500.000100")
        XCTAssertEqual(frame["operator_nonce"] as? String, "nonce-M1", "verb sent without the nonce: \(frame.keys.sorted())")
        XCTAssertFalse(frame.keys.contains("thread_ts"), "a conversation's mark read names no thread")
    }

    func testAThreadMarkReadNamesItsThread() throws {
        let c = try connectClient(to: [.init(features: nil, operatorNonce: "nonce-M2")])
        waitForWelcome(connection: 0, c)

        XCTAssertTrue(c.slackMarkRead(requestId: "req-m", conversation: "C0GENERAL", threadTs: "1796914500.000100",
                                      upToTs: "1796914620.000100"))
        waitForFrame("slack_mark_read", connection: 0)

        let frame = try XCTUnwrap(frames(connection: 0, "slack_mark_read").first)
        XCTAssertEqual(frame["thread_ts"] as? String, "1796914500.000100")
        XCTAssertEqual(frame["up_to_ts"] as? String, "1796914620.000100")
        XCTAssertEqual(frame["operator_nonce"] as? String, "nonce-M2")
    }

    func testASlackConversationRequestEchoesTheNonceFromTheWelcome() throws {
        let c = try connectClient(to: [.init(features: nil, operatorNonce: "nonce-C1")])
        waitForWelcome(connection: 0, c)

        XCTAssertTrue(c.slackConversationRequest(requestId: "req-c", conversation: "C0GENERAL", threadTs: nil, before: nil))
        waitForFrame("slack_conversation_request", connection: 0)

        let frame = try XCTUnwrap(frames(connection: 0, "slack_conversation_request").first)
        XCTAssertEqual(frame["request_id"] as? String, "req-c")
        XCTAssertEqual(frame["conversation"] as? String, "C0GENERAL")
        XCTAssertEqual(frame["limit"] as? Int, 50)
        XCTAssertEqual(frame["operator_nonce"] as? String, "nonce-C1", "verb sent without the nonce: \(frame.keys.sorted())")
        XCTAssertFalse(frame.keys.contains("thread_ts"))
        XCTAssertFalse(frame.keys.contains("before"))
    }

    func testAnOlderPageRequestNamesItsThreadAndBefore() throws {
        let c = try connectClient(to: [.init(features: nil, operatorNonce: "nonce-C2")])
        waitForWelcome(connection: 0, c)

        XCTAssertTrue(c.slackConversationRequest(requestId: "req-c", conversation: "C0GENERAL",
                                                 threadTs: "1796914500.000100", before: "1796914200.000100"))
        waitForFrame("slack_conversation_request", connection: 0)

        let frame = try XCTUnwrap(frames(connection: 0, "slack_conversation_request").first)
        XCTAssertEqual(frame["thread_ts"] as? String, "1796914500.000100")
        XCTAssertEqual(frame["before"] as? String, "1796914200.000100")
    }

    func testWithNoNonceNeitherNewVerbIsSent() throws {
        let c = try connectClient(to: [.init(features: nil)])
        waitForWelcome(connection: 0, c)

        XCTAssertFalse(c.slackMarkRead(requestId: "req-m", conversation: "C0GENERAL", threadTs: nil, upToTs: "1796914500.000100"))
        XCTAssertFalse(c.slackConversationRequest(requestId: "req-c", conversation: "C0GENERAL", threadTs: nil, before: nil))
        probe(connection: 0, c)

        XCTAssertEqual(frames(connection: 0, "slack_mark_read").count, 0, "mark read was written with no nonce")
        XCTAssertEqual(frames(connection: 0, "slack_conversation_request").count, 0)
    }

    func testANewVerbNeverCarriesAPreviousConnectionsNonce() throws {
        let c = try connectClient(to: [
            .init(features: nil, end: .afterFirstDecisionAnswer, operatorNonce: "nonce-old"),
            .init(features: nil),
        ])
        waitForWelcome(connection: 0, c)
        c.decisionAnswer(requestId: "req-before", choiceId: "approve")
        XCTAssertTrue(waitUntil(5) { !self.frames(connection: 0, "decision_answer").isEmpty })

        waitForWelcome(connection: 1, c)
        XCTAssertFalse(c.slackMarkRead(requestId: "req-m", conversation: "C0GENERAL", threadTs: nil, upToTs: "1796914500.000100"),
                       "the old connection's nonce was reused")
        XCTAssertFalse(c.slackConversationRequest(requestId: "req-c", conversation: "C0GENERAL", threadTs: nil, before: nil),
                       "the old connection's nonce was reused")
        probe(connection: 1, c)
        XCTAssertEqual(frames(connection: 1, "slack_mark_read").count, 0)
        XCTAssertEqual(frames(connection: 1, "slack_conversation_request").count, 0)
    }

    func testAfterAReconnectOnlyTheNewWelcomesNonceIsSent() throws {
        let c = try connectClient(to: [
            .init(features: nil, end: .afterFirstDecisionAnswer, operatorNonce: "nonce-old"),
            .init(features: nil, operatorNonce: "nonce-new"),
        ])
        waitForWelcome(connection: 0, c)
        c.decisionAnswer(requestId: "req-before", choiceId: "approve")
        XCTAssertTrue(waitUntil(5) { !self.frames(connection: 0, "decision_answer").isEmpty })

        waitForWelcome(connection: 1, c)
        XCTAssertTrue(c.slackMarkRead(requestId: "req-m", conversation: "C0GENERAL", threadTs: nil, upToTs: "1796914500.000100"))
        XCTAssertTrue(c.slackConversationRequest(requestId: "req-c", conversation: "C0GENERAL", threadTs: nil, before: nil))
        waitForFrame("slack_mark_read", connection: 1)
        waitForFrame("slack_conversation_request", connection: 1)

        XCTAssertEqual(frames(connection: 1, "slack_mark_read").first?["operator_nonce"] as? String, "nonce-new")
        XCTAssertEqual(frames(connection: 1, "slack_conversation_request").first?["operator_nonce"] as? String, "nonce-new")
    }
}

// MARK: - The view

final class FredSlackMarkReadTests: FredSlackViewTestCase {

    private let parent = SlackTestFixtures.parent

    /// "<conversation>|<thread or ->|<up_to_ts>" for each Mark read sent.
    private func sent() -> [String] {
        fake.markReadCalls.map { "\($0.conversation)|\($0.threadTs ?? "-")|\($0.upToTs)" }
    }

    private func ok() -> SlackResult { SlackResult(requestId: "r", op: .markRead, ok: true) }
    private func refused(_ reason: SlackRefusal) -> SlackResult { SlackResult(requestId: "r", op: .markRead, ok: false, reason: reason) }

    private func makeCurrent(_ event: NSEvent) {
        _ = NSApplication.shared
        NSApp.postEvent(event, atStart: true)
        _ = NSApp.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 1), inMode: .default, dequeue: true)
    }

    private func newerFrame(thread: String? = nil, newest: String) throws -> SlackConversationFrame {
        try SlackTestFixtures.frame(thread: thread, messages: [
            SlackTestFixtures.message(ts: "1796914500.000100", text: "Anyone free to review?"),
            SlackTestFixtures.message(ts: newest, name: "Olive Other", text: "new since you looked"),
        ], newest: newest)
    }

    // MARK: What is marked

    func testMarkReadSendsTheNewestShownTsForTheConversationOnScreen() throws {
        let view = try makeLoadedView()
        XCTAssertEqual(view.markReadButtonTitle, "Mark read")
        XCTAssertTrue(view.markReadIsVisible)
        XCTAssertEqual(view.state.newestShownTs, "1796914500.000100")

        click(view.markReadButton)

        XCTAssertEqual(sent(), ["C0GENERAL|-|1796914500.000100"])
    }

    func testMarkReadMarksWhatTheDaemonSaidWasShownNotJustTheLastMessage() throws {
        let view = makeView()
        load(view, try SlackTestFixtures.frame(messages: [
            SlackTestFixtures.message(ts: "1796914200.000100"), SlackTestFixtures.message(ts: "1796914300.000100"),
        ], newest: "1796914250.000100"))

        click(view.markReadButton)

        XCTAssertEqual(sent(), ["C0GENERAL|-|1796914250.000100"])
    }

    func testWithNoNewestTsFromTheDaemonMarkReadUsesTheLastMessageShown() throws {
        let view = makeView()
        load(view, try SlackTestFixtures.frame(messages: [
            SlackTestFixtures.message(ts: "1796914200.000100"), SlackTestFixtures.message(ts: "1796914300.000100"),
        ]))

        click(view.markReadButton)

        XCTAssertEqual(sent(), ["C0GENERAL|-|1796914300.000100"])
    }

    func testMarkReadInAThreadSendsTheThreadAndItsNewestShownTs() throws {
        let view = try makeLoadedView(threadTs: parent)
        XCTAssertEqual(view.state.newestShownTs, "1796914620.000100")

        click(view.markReadButton)

        XCTAssertEqual(sent(), ["C0GENERAL|\(parent)|1796914620.000100"])
    }

    func testPagingBackDoesNotChangeWhatMarkReadMarks() throws {
        let view = try makeLoadedView()
        view.loadOlder()
        answer(try SlackTestFixtures.frame(messages: [SlackTestFixtures.message(ts: "1796914000.000100")], newest: "1796914000.000100"))

        click(view.markReadButton)

        XCTAssertEqual(sent(), ["C0GENERAL|-|1796914500.000100"])
    }

    func testThereIsNothingToMarkBeforeTheMessagesHaveLoaded() throws {
        let view = makeView()
        view.load()
        click(view.markReadButton)
        XCTAssertEqual(sent(), [])
        XCTAssertFalse(view.markReadFromKeystroke(markReadKey(in: try XCTUnwrap(view.window))))
        XCTAssertEqual(sent(), [])
    }

    // MARK: Only a person marks

    func testAnAccessibilityPressWithVoiceOverOffMarksNothing() throws {
        let view = try makeLoadedView()

        _ = view.markReadButton.accessibilityPerformPress()

        XCTAssertEqual(sent(), [], "no person gate on Mark read: an Accessibility press marked")
    }

    func testAnAccessibilityPressWithVoiceOverOnMarks() throws {
        let view = try makeLoadedView(voiceOver: true)
        _ = view.markReadButton.accessibilityPerformPress()
        XCTAssertEqual(sent(), ["C0GENERAL|-|1796914500.000100"])
    }

    func testAProgrammaticClickMarksNothingEvenWhenAFreshClickIsCurrent() throws {
        let view = try makeLoadedView()
        makeCurrent(GestureFixtures.mouse(.leftMouseUp, in: try XCTUnwrap(view.window)))

        view.markReadButton.performClick(nil)

        XCTAssertEqual(sent(), [], "no person gate on Mark read: a programmatic click marked")
    }

    func testAnAppControlClickMarksNothing() throws {
        let view = try makeLoadedView(voiceOver: true)
        let marked = try GestureFixtures.marked(GestureFixtures.mouse(.leftMouseUp, in: try XCTUnwrap(view.window), timestamp: gateNow))
        view.markReadButton.whileHandling(marked) { view.markReadButton.performClick(nil) }
        XCTAssertEqual(sent(), [])
    }

    func testAKeyPressInAnotherWindowMarksNothing() throws {
        let view = try makeLoadedView()
        let other = GestureFixtures.offscreenWindow()
        windows.append(other)

        _ = view.markReadFromKeystroke(markReadKey(in: other))

        XCTAssertEqual(sent(), [], "a key event from another window marked")
    }

    func testAStaleKeyPressMarksNothing() throws {
        let view = try makeLoadedView()
        _ = view.markReadFromKeystroke(markReadKey(in: try XCTUnwrap(view.window), timestamp: gateNow - 5))
        XCTAssertEqual(sent(), [])
    }

    func testCommandShiftMFromAPersonMarksTheConversationOnScreen() throws {
        let view = try makeLoadedView()

        let used = view.markReadFromKeystroke(markReadKey(in: try XCTUnwrap(view.window)))

        XCTAssertTrue(used)
        XCTAssertEqual(sent(), ["C0GENERAL|-|1796914500.000100"])
    }

    func testTheTabMarksTheThreadWhenTheKeyboardIsInItAndTheConversationOtherwise() throws {
        let frames = try SlackTestFixtures.goldenFrames()
        let tab = try makeTab()
        tab.select(conversationId: "C0GENERAL")
        answer(frames[0])
        tab.openThread(parent)
        answer(frames[1])
        let window = try XCTUnwrap(tab.window)
        let conversationView = try XCTUnwrap(tab.conversationView)
        let threadView = try XCTUnwrap(tab.threadView)

        window.makeFirstResponder(try XCTUnwrap(conversationView.messageViews.first).body)
        XCTAssertTrue(tab.handleMarkReadKey(markReadKey(in: window)))
        XCTAssertEqual(sent(), ["C0GENERAL|-|1796914500.000100"])
        fake.markReadCalls[0].done(ok())

        window.makeFirstResponder(try XCTUnwrap(threadView.messageViews.first).body)
        XCTAssertEqual((window.firstResponder as? NSView)?.isDescendant(of: threadView), true)
        XCTAssertTrue(tab.handleMarkReadKey(markReadKey(in: window)))
        XCTAssertEqual(sent(), ["C0GENERAL|-|1796914500.000100", "C0GENERAL|\(parent)|1796914620.000100"])
    }

    func testTheTabDoesNotMarkAnythingForAKeyFromAnotherWindow() throws {
        let tab = try makeTab()
        tab.select(conversationId: "C0GENERAL")
        answer(try SlackTestFixtures.goldenFrames()[0])
        let other = GestureFixtures.offscreenWindow()
        windows.append(other)

        _ = tab.handleMarkReadKey(markReadKey(in: other))

        XCTAssertEqual(sent(), [])
    }

    func testTheTabHasNothingToMarkWhenNothingIsOpenOrSignedOut() throws {
        let tab = try makeTab()
        XCTAssertFalse(tab.handleMarkReadKey(markReadKey(in: try XCTUnwrap(tab.window))), "no conversation is open")

        tab.select(conversationId: "C0GENERAL")
        answer(try SlackTestFixtures.goldenFrames()[0])
        render(tab, try SlackTestFixtures.slackState("slack-state-signed-out-ended.json"))
        XCTAssertFalse(tab.handleMarkReadKey(markReadKey(in: try XCTUnwrap(tab.window))))
        XCTAssertEqual(sent(), [])
    }

    func testCommandShiftMInTheSurfaceMarksOnlyInTheSlackTabAndOnlyWithBothModifiers() throws {
        let frames = try SlackTestFixtures.goldenFrames()
        let surface = try makeSurface(slack: try SlackTestFixtures.slackState("slack-state.json"))
        surface.selectTab(.slack)
        surface.slackTabView.select(conversationId: "C0GENERAL")
        answer(frames[0])
        let window = try XCTUnwrap(surface.window)

        // The surface's own tab uses the real person gate, so events carry the real clock.
        func key(_ flags: NSEvent.ModifierFlags) -> NSEvent {
            NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags,
                             timestamp: ProcessInfo.processInfo.systemUptime,
                             windowNumber: window.windowNumber, context: nil, characters: "m",
                             charactersIgnoringModifiers: "m", isARepeat: false, keyCode: 46)!
        }

        _ = surface.performKeyEquivalent(with: key([.command]))
        XCTAssertEqual(sent(), [], "⌘M alone is not Mark read")

        surface.selectTab(.needsYou)
        _ = surface.performKeyEquivalent(with: key([.command, .shift]))
        XCTAssertEqual(sent(), [], "⌘⇧M outside the Slack tab is not Mark read")

        surface.selectTab(.slack)
        XCTAssertTrue(surface.performKeyEquivalent(with: key([.command, .shift])))
        XCTAssertEqual(sent(), ["C0GENERAL|-|1796914500.000100"])
    }

    // MARK: When Slack's own Mark read is not available (a read-only app)

    private func refusedUnavailable() -> SlackResult {
        SlackResult(requestId: "r", op: .markRead, ok: false, reason: .markReadUnavailable)
    }

    func testOnAReadOnlyAppAConversationOffersMarkReadInFredWithThePlainReason() throws {
        let view = try makeLoadedView(markReadAvailable: false)

        XCTAssertTrue(view.markReadIsVisible)
        XCTAssertTrue(view.markReadIsEnabled)
        XCTAssertEqual(view.markReadButtonTitle, "Mark read in Fred")
        XCTAssertEqual(view.helpText, "Slack's own read mark needs another permission; this only marks it read in Fred")
        XCTAssertEqual(sent(), [], "nothing is sent until a person presses")
    }

    func testMarkReadInFredOnAReadOnlyAppSendsForAPersonAndSaysItMarkedInFredWhenTheDaemonAnswersUnavailable() throws {
        let view = try makeLoadedView(markReadAvailable: false)

        click(view.markReadButton)
        XCTAssertEqual(sent(), ["C0GENERAL|-|1796914500.000100"])
        fake.markReadCalls[0].done(refusedUnavailable())

        XCTAssertEqual(view.noteText, "Marked read in Fred.")
        XCTAssertEqual(view.markReadButtonTitle, "Mark read in Fred")
        XCTAssertTrue(view.markReadIsEnabled)
    }

    func testMarkReadInFredOnAReadOnlyAppGoesThroughTheSamePersonGate() throws {
        let view = try makeLoadedView(markReadAvailable: false)
        _ = view.markReadButton.accessibilityPerformPress()   // VoiceOver is off
        view.markReadButton.performClick(nil)
        let marked = try GestureFixtures.marked(GestureFixtures.mouse(.leftMouseUp, in: try XCTUnwrap(view.window), timestamp: gateNow))
        view.markReadButton.whileHandling(marked) { view.markReadButton.performClick(nil) }
        _ = view.markReadFromKeystroke(markReadKey(in: try XCTUnwrap(view.window), timestamp: gateNow - 5))
        XCTAssertEqual(sent(), [])

        XCTAssertTrue(view.markReadFromKeystroke(markReadKey(in: try XCTUnwrap(view.window))))
        XCTAssertEqual(sent(), ["C0GENERAL|-|1796914500.000100"])
    }

    func testAThreadsMarkReadIsAlwaysInFredEvenWhenSlackCouldMark() throws {
        for available in [true, false] {
            let view = try makeLoadedView(threadTs: parent, markReadAvailable: available)
            XCTAssertTrue(view.markReadIsVisible, "available: \(available)")
            XCTAssertEqual(view.markReadButtonTitle, "Mark read in Fred", "available: \(available)")
            XCTAssertEqual(view.helpText, "Marks read in Fred only (Slack keeps its own thread state).")
        }
    }

    func testAConversationWithWriteScopesKeepsTheSlackMarkRead() throws {
        let view = try makeLoadedView(markReadAvailable: true)
        XCTAssertEqual(view.markReadButtonTitle, "Mark read")
        XCTAssertEqual(view.helpText, "")
        click(view.markReadButton)
        fake.markReadCalls[0].done(ok())
        XCTAssertEqual(view.noteText, "Marked read.")
    }

    func testViewingScrollingAndPagingNeverMarkAnythingOnAReadOnlyApp() throws {
        let view = makeView(markReadAvailable: false)
        load(view, try SlackTestFixtures.busyFrame(count: 40, hasMore: true))
        view.loadOlder()
        answer(try SlackTestFixtures.frame(messages: [SlackTestFixtures.message(ts: "1796914000.000100")]))
        view.highlight(ts: "1796914101.000100")
        XCTAssertEqual(sent(), [])
    }

    func testTheTabKeepsMarkReadInFredWhenANewStateSaysSlacksOwnIsUnavailableAndSwitchesBack() throws {
        func state(markRead: Bool) -> SlackState {
            SlackState(status: FredSourceStatus(source: .slack, state: .checked, checkedAt: SlackTestFixtures.t0, hasData: true),
                       workspace: SlackTestFixtures.workspace, me: SlackMe(userId: "U0SAMPLEME", name: "Sam Sample"),
                       markReadAvailable: markRead,
                       conversations: [SlackConversationRow(id: "C0GENERAL", kind: .public, name: "general", section: .channels)])
        }
        let tab = makeTab(slack: state(markRead: true))
        tab.select(conversationId: "C0GENERAL")
        answer(try SlackTestFixtures.goldenFrames()[0])
        let view = try XCTUnwrap(tab.conversationView)
        XCTAssertEqual(view.markReadButtonTitle, "Mark read")

        render(tab, state(markRead: false))
        XCTAssertTrue(view.markReadIsVisible)
        XCTAssertEqual(view.markReadButtonTitle, "Mark read in Fred")
        XCTAssertEqual(sent(), [])

        render(tab, state(markRead: true))
        XCTAssertEqual(view.markReadButtonTitle, "Mark read")
    }

    // MARK: Opening is only reading

    func testOpeningAConversationAndAThreadSendsOnlyConversationRequests() throws {
        let frames = try SlackTestFixtures.goldenFrames()
        let tab = try makeTab()

        tab.select(conversationId: "C0GENERAL")
        answer(frames[0])
        tab.openThread(parent)
        answer(frames[1])

        XCTAssertEqual(fake.conversationCalls.count, 2)
        XCTAssertEqual(sent(), [], "opening marked something read")
    }

    func testOpeningFromNeedsYouRowsMarksNothing() throws {
        let surface = try makeSurface(slack: try SlackTestFixtures.slackState("slack-state.json"))
        for row in [2, 3, 4] { surface.selectNeedsYouRow(row) }
        for index in fake.conversationCalls.indices { answer(try SlackTestFixtures.goldenFrames()[0], call: index) }
        XCTAssertFalse(fake.conversationCalls.isEmpty)
        XCTAssertEqual(sent(), [])
    }

    func testLoadingPagingAndHighlightingMarkNothing() throws {
        let view = try makeLoadedView(highlight: "1796914300.000100")
        view.loadOlder()
        answer(try SlackTestFixtures.frame(messages: [SlackTestFixtures.message(ts: "1796914000.000100")]))
        view.load()
        answer(try SlackTestFixtures.goldenFrames()[0])
        XCTAssertEqual(sent(), [])
    }

    // MARK: While it is out

    func testWhileMarkingTheButtonSaysSoAndASecondPressSendsNothing() throws {
        let view = try makeLoadedView()

        click(view.markReadButton)
        XCTAssertEqual(view.markReadButtonTitle, "Marking read…")
        XCTAssertFalse(view.markReadIsEnabled)

        click(view.markReadButton)
        XCTAssertTrue(view.markReadFromKeystroke(markReadKey(in: try XCTUnwrap(view.window))))
        XCTAssertEqual(sent().count, 1, "a second Mark read while one is out")

        fake.markReadCalls[0].done(ok())
        XCTAssertEqual(view.markReadButtonTitle, "Mark read")
        XCTAssertTrue(view.markReadIsEnabled)
        XCTAssertEqual(view.noteText, "Marked read.")
    }

    // MARK: Refusals

    func testEachRefusalHasItsWordsAndMarkReadCanBeTriedAgain() throws {
        let words: [(SlackRefusal, String)] = [
            (.rateLimited, "Slack asked Fred to slow down; try again in a minute."),
            (.network, "Couldn't reach Slack."),
            (.other, "Couldn't mark read."),
            (.notSignedIn, "Couldn't mark read."),
            (.markReadUnavailable, "Marked read in Fred."),   // Slack was not asked; Fred kept its own mark
            (.notFound, "Couldn't mark read."),
            (.markReadOlder, "That is older than what Slack already shows as read."),
        ]
        for (reason, expected) in words {
            let view = try makeLoadedView()
            let reloads = fake.conversationCalls.count
            click(view.markReadButton)

            fake.markReadCalls.last!.done(refused(reason))

            XCTAssertEqual(view.noteText, expected, "\(reason)")
            XCTAssertEqual(view.markReadButtonTitle, "Mark read", "\(reason)")
            XCTAssertTrue(view.markReadIsEnabled, "\(reason): can try again")
            XCTAssertEqual(fake.conversationCalls.count, reloads, "\(reason): only beyond_newest reloads")
        }
    }

    func testARefusalWithNoReasonSaysItCouldNotMarkRead() throws {
        let view = try makeLoadedView()
        click(view.markReadButton)
        fake.markReadCalls[0].done(SlackResult(requestId: "r", op: .markRead, ok: false, reason: nil))
        XCTAssertEqual(view.noteText, "Couldn't mark read.")
    }

    func testBeyondNewestReloadsOnceAndRetriesOnceWithTheNewNewestTs() throws {
        let view = try makeLoadedView()
        click(view.markReadButton)
        XCTAssertEqual(sent(), ["C0GENERAL|-|1796914500.000100"])
        let loads = fake.conversationCalls.count

        fake.markReadCalls[0].done(refused(.beyondNewest))

        XCTAssertEqual(fake.conversationCalls.count, loads + 1, "one reload")
        XCTAssertNil(fake.conversationCalls.last?.before, "the newest page")
        XCTAssertNil(fake.conversationCalls.last?.threadTs)
        XCTAssertEqual(sent().count, 1, "the retry waits for the reload")

        answer(try newerFrame(newest: "1796914900.000100"))

        XCTAssertEqual(sent(), ["C0GENERAL|-|1796914500.000100", "C0GENERAL|-|1796914900.000100"], "one automatic retry")
        XCTAssertEqual(view.state.newestShownTs, "1796914900.000100")

        fake.markReadCalls[1].done(refused(.beyondNewest))

        XCTAssertEqual(fake.conversationCalls.count, loads + 1, "no second reload")
        XCTAssertEqual(sent().count, 2, "no second retry")
        XCTAssertEqual(view.noteText, "Couldn't mark read.")
        XCTAssertEqual(view.markReadButtonTitle, "Mark read")
        XCTAssertTrue(view.markReadIsEnabled)
    }

    func testTheRetryThatSucceedsSaysMarkedRead() throws {
        let view = try makeLoadedView()
        click(view.markReadButton)
        fake.markReadCalls[0].done(refused(.beyondNewest))
        answer(try newerFrame(newest: "1796914900.000100"))

        fake.markReadCalls[1].done(ok())

        XCTAssertEqual(view.noteText, "Marked read.")
        XCTAssertEqual(sent().count, 2)
    }

    func testAThreadsBeyondNewestReloadsThatThread() throws {
        let view = try makeLoadedView(threadTs: parent)
        click(view.markReadButton)

        fake.markReadCalls[0].done(refused(.beyondNewest))

        XCTAssertEqual(fake.conversationCalls.last?.threadTs, parent)
        answer(try newerFrame(thread: parent, newest: "1796914900.000100"))
        XCTAssertEqual(sent().last, "C0GENERAL|\(parent)|1796914900.000100")
    }

    func testWhenTheReloadFailsThereIsNoRetryAndTheViewSaysItCouldNotMarkRead() throws {
        let view = try makeLoadedView()
        click(view.markReadButton)
        fake.markReadCalls[0].done(refused(.beyondNewest))

        refuse(.network)

        XCTAssertEqual(sent().count, 1, "no retry without a fresh newest ts")
        XCTAssertEqual(view.noteText, "Couldn't mark read.")
        XCTAssertEqual(view.markReadButtonTitle, "Mark read")
        XCTAssertTrue(view.markReadIsEnabled)
    }

    func testAnAnswerThatComesAfterTheViewWasDiscardedChangesNothing() throws {
        let view = try makeLoadedView()
        click(view.markReadButton)
        let call = fake.markReadCalls[0]

        view.discard()
        call.done(ok())

        XCTAssertEqual(view.noteText, "")
    }

    // MARK: Threads are Fred's own

    func testOnlyAThreadSaysItsMarkReadIsInFredOnly() throws {
        let thread = try makeLoadedView(threadTs: parent)
        XCTAssertEqual(thread.helpText, "Marks read in Fred only (Slack keeps its own thread state).")

        let conversation = try makeLoadedView()
        XCTAssertEqual(conversation.helpText, "")
    }

    func testAMarkedThreadSaysMarkedInFredAndNeverClaimsSlackChanged() throws {
        let thread = try makeLoadedView(threadTs: parent)
        click(thread.markReadButton)
        fake.markReadCalls[0].done(ok())
        XCTAssertEqual(thread.noteText, "Marked read in Fred.")
        XCTAssertFalse(thread.noteText.contains("Slack"))

        let conversation = try makeLoadedView()
        click(conversation.markReadButton)
        fake.markReadCalls[1].done(ok())
        XCTAssertEqual(conversation.noteText, "Marked read.")
    }
}
