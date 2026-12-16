import XCTest
import AppKit
import NostromoKit

// Behavioural spec for the hardening of Fred's Slack conversation view (job S1f fix-ups): Return in the Ask Fred
// prompt is a person's key only, the messages held are bounded however far a person pages, app-control reads
// nothing of the Slack tab or a conversation, the text menu offers Copy and Select All only, Reload and "as of"
// tell a person how fresh the messages are, an unanswered request gives up, Open in Slack is checked when it
// opens, ⌘⇧M belongs to the window it was typed in, and no source file reaches for the network, an image or HTML.
//
// Synthetic data only. Nothing touches the network, the Keychain or `~/.nostromo`; clocks are injected, so no
// test depends on the time of day.

/// A clock a test moves by hand.
final class SlackTestClock {
    var now: Date
    init(_ start: Date = SlackTestFixtures.t0) { now = start }
    func advance(_ seconds: TimeInterval) { now = now.addingTimeInterval(seconds) }
    var read: () -> Date { { [unowned self] in self.now } }
}

private let base = 1_796_914_100

private func ts(_ n: Int) -> String { "\(n).000100" }

/// `count` messages numbered `from`..., oldest first, all on the same day.
private func page(from: Int, count: Int, hasMore: Bool = true) throws -> SlackConversationFrame {
    try SlackTestFixtures.frame(
        messages: (from..<(from + count)).map { SlackTestFixtures.message(ts: ts($0), text: "message \($0)") },
        hasMore: hasMore)
}

// MARK: - Return in the Ask Fred prompt

final class FredSlackPromptReturnTests: FredSlackViewTestCase {

    private func returnKey(in window: NSWindow, type: NSEvent.EventType = .keyDown, timestamp: TimeInterval? = nil,
                           isARepeat: Bool = false, shift: Bool = false) -> NSEvent {
        NSEvent.keyEvent(with: type, location: .zero, modifierFlags: shift ? [.shift] : [],
                         timestamp: timestamp ?? gateNow, windowNumber: window.windowNumber, context: nil,
                         characters: "\r", charactersIgnoringModifiers: "\r", isARepeat: isARepeat, keyCode: 36)!
    }

    /// A loaded view with the Ask Fred confirmation open for longer than the arm delay.
    private func armedView() throws -> (view: FredSlackConversationView, window: NSWindow, shown: String) {
        let view = try makeLoadedView()
        view.beginSeed()
        let window = try XCTUnwrap(view.window)
        let shown = view.promptText
        gateNow += PersonGate.armDelay + 0.1
        return (view, window, shown)
    }

    private func typeKey(_ event: NSEvent, into view: FredSlackConversationView) {
        view.promptTextView.keyDown(with: event)
    }

    /// After a refusal, a real Return does send: so the refusal was the gate's, not a setup mistake.
    private func assertARealReturnStillSends(_ view: FredSlackConversationView, in window: NSWindow, shown: String,
                                             file: StaticString = #filePath, line: UInt = #line) {
        typeKey(returnKey(in: window), into: view)
        XCTAssertEqual(fake.seeds.map(\.text), [shown], "a person's Return did not send", file: file, line: line)
    }

    func testReturnInThePromptSendsTheShownTextToFredForAPersonsKeyAfterTheArmDelay() throws {
        let (view, window, shown) = try armedView()
        XCTAssertTrue(view.promptTextView is FredPromptTextView)

        typeKey(returnKey(in: window), into: view)

        XCTAssertEqual(fake.seeds.map(\.text), [shown])
    }

    func testReturnBeforeTheArmDelayHasPassedSendsNothing() throws {
        let view = try makeLoadedView()
        view.beginSeed()
        let window = try XCTUnwrap(view.window)
        let shown = view.promptText

        typeKey(returnKey(in: window), into: view)
        gateNow += PersonGate.armDelay - 0.2
        typeKey(returnKey(in: window), into: view)
        XCTAssertTrue(fake.seeds.isEmpty, "a Return before the confirmation had been on screen long enough sent")

        gateNow += 0.3
        assertARealReturnStillSends(view, in: window, shown: shown)
    }

    func testAHeldReturnKeyRepeatingSendsNothing() throws {
        let (view, window, shown) = try armedView()
        typeKey(returnKey(in: window, isARepeat: true), into: view)
        XCTAssertTrue(fake.seeds.isEmpty)
        assertARealReturnStillSends(view, in: window, shown: shown)
    }

    func testAReturnKeyUpSendsNothing() throws {
        let (view, window, shown) = try armedView()
        typeKey(returnKey(in: window, type: .keyUp), into: view)
        XCTAssertTrue(fake.seeds.isEmpty)
        assertARealReturnStillSends(view, in: window, shown: shown)
    }

    func testAStaleReturnSendsNothing() throws {
        let (view, window, shown) = try armedView()
        typeKey(returnKey(in: window, timestamp: gateNow - 5), into: view)
        XCTAssertTrue(fake.seeds.isEmpty)
        assertARealReturnStillSends(view, in: window, shown: shown)
    }

    func testAReturnAppControlMadeSendsNothing() throws {
        let (view, window, shown) = try armedView()
        let marked = try GestureFixtures.marked(returnKey(in: window))
        XCTAssertEqual(marked.type, .keyDown, "the stamped event kept its type")
        XCTAssertEqual(marked.keyCode, 36, "the stamped event kept its key, or this proves nothing")

        typeKey(marked, into: view)

        XCTAssertTrue(fake.seeds.isEmpty, "an app-control Return sent")
        assertARealReturnStillSends(view, in: window, shown: shown)
    }

    func testAReturnTypedInAnotherWindowSendsNothing() throws {
        let (view, window, shown) = try armedView()
        let other = GestureFixtures.offscreenWindow()
        windows.append(other)

        typeKey(returnKey(in: other), into: view)

        XCTAssertTrue(fake.seeds.isEmpty, "another window's Return sent")
        assertARealReturnStillSends(view, in: window, shown: shown)
    }

    func testShiftReturnSendsNothing() throws {
        let (view, window, _) = try armedView()
        typeKey(returnKey(in: window, shift: true), into: view)
        XCTAssertTrue(fake.seeds.isEmpty, "Shift-Return is a new line, not Send")
    }

    func testReturnHandedStraightToTheViewFollowsTheSameRules() throws {
        let (view, window, shown) = try armedView()

        view.promptReturnPressed(returnKey(in: window, isARepeat: true))
        view.promptReturnPressed(returnKey(in: window, type: .keyUp))
        view.promptReturnPressed(returnKey(in: window, timestamp: gateNow - 5))
        XCTAssertTrue(fake.seeds.isEmpty)

        view.promptReturnPressed(returnKey(in: window))
        XCTAssertEqual(fake.seeds.map(\.text), [shown])
    }

    func testASecondReturnWhileTheSendIsOutDoesNotSendAgain() throws {
        let (view, window, shown) = try armedView()

        typeKey(returnKey(in: window), into: view)
        typeKey(returnKey(in: window), into: view)
        XCTAssertEqual(fake.seeds.map(\.text), [shown], "sent twice")

        click(view.sendButton)
        XCTAssertEqual(fake.seeds.count, 1, "Send while the first send is out sent again")
    }

    func testOnceFredHasTheMessageAFurtherReturnSendsNothing() throws {
        let (view, window, _) = try armedView()
        typeKey(returnKey(in: window), into: view)
        fake.seeds[0].done(nil)
        XCTAssertFalse(view.isConfirmingSeed)

        typeKey(returnKey(in: window), into: view)

        XCTAssertEqual(fake.seeds.count, 1)
    }

    func testTheSendButtonStillSendsForAPersonAndNotForAProgrammaticClick() throws {
        let (view, _, shown) = try armedView()

        view.sendButton.performClick(nil)
        XCTAssertTrue(fake.seeds.isEmpty, "a programmatic click sent")

        click(view.sendButton)
        XCTAssertEqual(fake.seeds.map(\.text), [shown])
    }

    func testAPromptEditorThatIsNotTheSlackOneStillConfirmsOnReturnItself() throws {
        // FredDetailView's prompt has no key hook: Return calls `onConfirm` as it always did.
        let window = GestureFixtures.offscreenWindow()
        windows.append(window)
        let editor = FredPromptTextView(frame: NSRect(x: 0, y: 0, width: 200, height: 60))
        var confirmed = 0
        editor.onConfirm = { confirmed += 1 }

        editor.keyDown(with: returnKey(in: window))

        XCTAssertEqual(confirmed, 1)
    }
}

// MARK: - The bounded window of messages

final class FredSlackBoundedWindowTests: FredSlackViewTestCase {

    private var window: Int { FredSlackConversationState.windowSize }

    func testTheWindowHoldsThreeHundredMessages() {
        XCTAssertEqual(FredSlackConversationState.windowSize, 300)
    }

    func testPagingBackTwoThousandMessagesNeverHoldsMoreThanTheWindowAndKeepsOrderWithoutRepeats() throws {
        var state = FredSlackConversationState()
        state.replace(with: try page(from: base, count: 30))
        let originalNewest = ts(base + 29)

        for k in 1...40 {
            state.prepend(try page(from: base - 50 * k, count: 50))

            XCTAssertLessThanOrEqual(state.messages.count, window, "after \(k) pages")
            // What is held is the oldest `window` of everything fetched, in order, once each.
            let fetched = Array((base - 50 * k)..<(base + 30))
            XCTAssertEqual(state.messages.map(\.ts), fetched.prefix(window).map(ts), "after \(k) pages")
            XCTAssertEqual(state.oldestTs, ts(base - 50 * k))
            XCTAssertEqual(state.hasNewer, fetched.count > window, "after \(k) pages")
            XCTAssertEqual(state.newestShownTs, originalNewest,
                           "after \(k) pages the high-water mark moved: Mark read would move Slack's mark backwards")
        }
        XCTAssertEqual(state.messages.count, window)
    }

    func testReplacingTheWindowWithTheNewestPageDropsTheNewerMarker() throws {
        var state = FredSlackConversationState()
        state.replace(with: try page(from: base, count: 30))
        for k in 1...8 { state.prepend(try page(from: base - 50 * k, count: 50)) }
        XCTAssertTrue(state.hasNewer)

        let newest = try page(from: base, count: 30)
        state.replace(with: newest)

        XCTAssertFalse(state.hasNewer)
        XCTAssertEqual(state.messages.map(\.ts), newest.messages.map(\.ts))
        XCTAssertEqual(state.newestShownTs, ts(base + 29))
    }

    func testAnOlderPageThatRepeatsHeldMessagesAddsNoDuplicates() throws {
        var state = FredSlackConversationState()
        state.replace(with: try page(from: base, count: 30))
        state.prepend(try page(from: base - 40, count: 50))   // 10 of these are already held

        XCTAssertEqual(state.messages.map(\.ts), (base - 40..<base + 30).map(ts))
    }

    // MARK: Through the view

    private func loadBusyNewestPage(_ view: FredSlackConversationView) throws {
        load(view, try page(from: base, count: 30))
    }

    /// Pages back through the view the way scrolling to the top does, answering each request as the daemon would.
    private func pageBack(_ view: FredSlackConversationView, pages: Int) throws {
        for k in 1...pages {
            let before = view.state.oldestTs
            scrollToTop(view)   // a person scrolling up: reaching the top asks for the page by itself
            view.loadOlder()    // (a no-op when that already did)
            let call = try XCTUnwrap(fake.conversationCalls.last)
            XCTAssertEqual(call.before, before, "page \(k) asked for the wrong page")
            XCTAssertTrue(view.isLoadingOlder)
            // Straight to the completion: `answer` also lays every window out, which is not what is timed here.
            call.done(.frame(try page(from: base - 50 * k, count: 50)))
            XCTAssertFalse(view.isLoadingOlder)
        }
    }

    func testPagingBackThroughTheViewKeepsTheWindowAndTheViewsSmallAndIsNotSlow() throws {
        let view = makeView()
        try loadBusyNewestPage(view)
        let started = Date()

        try pageBack(view, pages: 40)   // 2,000 older messages

        let elapsed = Date().timeIntervalSince(started)
        XCTAssertLessThan(elapsed, 30, "paging 2,000 messages back took \(elapsed)s: it must not be quadratic")
        XCTAssertLessThanOrEqual(view.state.messages.count, window)
        XCTAssertEqual(view.state.messages.count, window)
        XCTAssertTrue(view.state.hasNewer)
        XCTAssertLessThan(view.liveRowCount, 60, "views exist only near the visible part of the list")
        XCTAssertGreaterThan(view.liveRowCount, 0)
        XCTAssertEqual(view.rowCount, view.state.messages.count + 1, "the rows are the window (and one date header)")
        XCTAssertEqual(view.messageViews.count + view.dateHeaderTexts.count, view.liveRowCount)
    }

    func testMarkReadAfterPagingBackKeepsUpToAtTheHighWaterMark() throws {
        let view = makeView()
        try loadBusyNewestPage(view)
        try pageBack(view, pages: 8)   // 30 + 400 messages fetched: the newest 130 were dropped
        let newestHeld = try XCTUnwrap(view.state.messages.last).ts
        XCTAssertNotEqual(newestHeld, ts(base + 29))

        click(view.markReadButton)

        XCTAssertEqual(fake.markReadCalls.map(\.upToTs), [ts(base + 29)],
                       "Slack's read mark must never be moved below what the person was shown")
    }

    func testAReloadResetsTheHighWaterMarkToTheNewNewest() throws {
        let view = makeView()
        try loadBusyNewestPage(view)
        try pageBack(view, pages: 8)

        view.load()
        answer(try page(from: base + 5, count: 30))   // five newer messages arrived
        click(view.markReadButton)

        XCTAssertEqual(fake.markReadCalls.map(\.upToTs), [ts(base + 34)])
    }

    func testANewMessageDoesNotRaiseTheHighWaterMarkUntilItIsShown() throws {
        var state = FredSlackConversationState()
        state.replace(with: try page(from: base, count: 30))

        // An older page whose frame says newer messages exist: only a load of the newest page shows them.
        state.prepend(try SlackTestFixtures.frame(
            messages: (base - 50..<base).map { SlackTestFixtures.message(ts: ts($0), text: "m \($0)") },
            hasMore: true, newest: ts(base + 99)))

        XCTAssertEqual(state.newestShownTs, ts(base + 29))
        state.replace(with: try page(from: base + 5, count: 30))
        XCTAssertEqual(state.newestShownTs, ts(base + 34), "a load that shows it raises it")
    }

    // MARK: A late older page

    func testAnOlderPageStillInFlightWhenTheNewestPageReloadsIsDropped() throws {
        let view = makeView()
        try loadBusyNewestPage(view)
        view.loadOlder()
        let olderIndex = fake.conversationCalls.count - 1
        XCTAssertTrue(view.isLoadingOlder)

        view.load()   // Reload
        XCTAssertFalse(view.isLoadingOlder, "the reload retires the older request")
        answer(try page(from: base + 100, count: 30))
        XCTAssertEqual(view.state.messages.map(\.ts), (base + 100..<base + 130).map(ts))

        answer(try page(from: base - 50, count: 50), call: olderIndex)   // the late older page

        XCTAssertEqual(view.state.messages.map(\.ts), (base + 100..<base + 130).map(ts),
                       "a late older page left a silent gap between it and the reloaded page")
        view.loadOlder()
        XCTAssertEqual(fake.conversationCalls.last?.before, ts(base + 100), "paging works again after the reload")
    }

    // MARK: Row heights across a reload

    func testAMessageThatGainedRepliesGetsItsNewHeightAfterAReload() throws {
        let view = makeView()
        let first = try SlackTestFixtures.frame(messages: [SlackTestFixtures.message(ts: ts(base), text: "one line")])
        load(view, first)
        let before = try XCTUnwrap(view.messageViews.first).frame.height

        view.load()
        answer(try SlackTestFixtures.frame(messages: [
            SlackTestFixtures.message(ts: ts(base), text: "one line", threadTs: ts(base), replyCount: 3)]))

        let after = try XCTUnwrap(view.messageViews.first).frame.height
        XCTAssertGreaterThan(after, before, "the old cached height was kept, so the replies line is clipped")
    }
    func testBeforeAnythingWasDroppedMarkReadStillMarksTheNewestShown() throws {
        let view = makeView()
        try loadBusyNewestPage(view)
        try pageBack(view, pages: 3)

        click(view.markReadButton)

        XCTAssertEqual(fake.markReadCalls.map(\.upToTs), [ts(base + 29)])
    }

    func testScrollingBackToTheBottomAfterPagingAwayAsksForTheNewestPageAgain() throws {
        let view = makeView()
        try loadBusyNewestPage(view)
        try pageBack(view, pages: 8)
        XCTAssertTrue(view.state.hasNewer)
        let before = fake.conversationCalls.count

        scrollToBottom(view)

        XCTAssertEqual(fake.conversationCalls.count, before + 1, "scrolling to the bottom did not ask for anything")
        let asked = try XCTUnwrap(fake.conversationCalls.last)
        XCTAssertNil(asked.before, "the way forward is the newest page")
        XCTAssertEqual(asked.conversation, "C0GENERAL")

        answer(try page(from: base, count: 30))
        XCTAssertFalse(view.state.hasNewer)
        XCTAssertEqual(view.state.messages.last?.ts, ts(base + 29))
    }

    func testScrollingToTheBottomWhenNothingWasDroppedAsksForNothing() throws {
        let view = makeView()
        try loadBusyNewestPage(view)
        try pageBack(view, pages: 2)
        let before = fake.conversationCalls.count

        scrollToBottom(view)

        XCTAssertEqual(fake.conversationCalls.count, before)
    }

    private func conversationScroll(in view: NSView) -> NSScrollView? {
        if let s = view as? NSScrollView, s.documentView is FredSlackFlippedView { return s }
        for sub in view.subviews { if let found = conversationScroll(in: sub) { return found } }
        return nil
    }

    private func scrollToTop(_ view: FredSlackConversationView) {
        guard let scroll = conversationScroll(in: view) else { return XCTFail("the message list was not found") }
        scroll.contentView.scroll(to: .zero)
        scroll.reflectScrolledClipView(scroll.contentView)
    }

    private func scrollToBottom(_ view: FredSlackConversationView, file: StaticString = #filePath, line: UInt = #line) {
        guard let scroll = conversationScroll(in: view), let document = scroll.documentView else {
            return XCTFail("the message list was not found", file: file, line: line)
        }
        let clip = scroll.contentView
        clip.scroll(to: NSPoint(x: 0, y: max(0, document.frame.height - clip.bounds.height)))
        scroll.reflectScrolledClipView(clip)
    }
}

// MARK: - Writing Tools and the focused message

final class FredSlackWritingToolsTests: FredSlackViewTestCase {

    private func assertNoWritingTools(_ view: NSTextView, _ what: String, file: StaticString = #filePath, line: UInt = #line) {
        if #available(macOS 15.0, *) {
            XCTAssertEqual(view.writingToolsBehavior, NSWritingToolsBehavior.none, "\(what) offers Writing Tools",
                           file: file, line: line)
        }
        let item = NSMenuItem(title: "Writing Tools", action: Selector(("showWritingTools:")), keyEquivalent: "")
        XCTAssertFalse(view.validateUserInterfaceItem(item), "\(what): the Edit menu offers Writing Tools",
                       file: file, line: line)
    }

    func testTheMessageBodyOffersNoWritingTools() throws {
        let view = try makeLoadedView()
        assertNoWritingTools(try XCTUnwrap(view.messageViews.first).body, "the message body")
    }

    func testTheSenderLineOffersNoWritingTools() {
        assertNoWritingTools(FredSlackLabelText.make(), "the sender line")
    }

    func testTheAskFredPromptOffersNoWritingToolsAndNoSpellingOrReplacementServices() throws {
        let view = try makeLoadedView()
        let prompt = view.promptTextView
        assertNoWritingTools(prompt, "the prompt")
        XCTAssertFalse(prompt.isAutomaticTextCompletionEnabled)
        XCTAssertFalse(prompt.isAutomaticSpellingCorrectionEnabled)
        XCTAssertFalse(prompt.isContinuousSpellCheckingEnabled)
        XCTAssertFalse(prompt.isAutomaticTextReplacementEnabled)
        XCTAssertFalse(prompt.isGrammarCheckingEnabled)
    }

    func testOtherEditMenuItemsStillValidateOnTheBody() throws {
        let view = try makeLoadedView()
        let body = try XCTUnwrap(view.messageViews.first).body
        let copy = NSMenuItem(title: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "")
        let selectAll = NSMenuItem(title: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "")
        XCTAssertTrue(body.validateUserInterfaceItem(selectAll))
        _ = body.validateUserInterfaceItem(copy)
    }
}

final class FredSlackFocusGoneKeyTests: FredSlackViewTestCase {

    private func longThread(_ n: Int) throws -> SlackConversationFrame {
        try SlackTestFixtures.frame(thread: SlackTestFixtures.parent, messages: (0..<n).map {
            SlackTestFixtures.message(ts: "\(1_796_914_500 + $0).000100", text: "reply \($0)",
                                      threadTs: SlackTestFixtures.parent)
        })
    }

    func testCommandShiftMDoesNotFallBackToTheConversationWhenTheFocusedThreadMessageScrolledAway() throws {
        let tab = try makeTab()
        tab.select(conversationId: "C0GENERAL")
        answer(try SlackTestFixtures.goldenFrames()[0])
        tab.openThread(SlackTestFixtures.parent)
        answer(try longThread(80))
        let window = try XCTUnwrap(tab.window)
        let thread = try XCTUnwrap(tab.threadView)
        let focused = try XCTUnwrap(thread.messageViews.last)
        window.makeFirstResponder(focused.body)

        // Scroll the thread to its top: the focused (newest) message's view is dropped.
        var scroll: NSScrollView?
        func find(_ v: NSView) { if let s = v as? NSScrollView, s.documentView is FredSlackFlippedView { scroll = s }
                                 v.subviews.forEach(find) }
        find(thread)
        let s = try XCTUnwrap(scroll)
        s.contentView.scroll(to: .zero)
        s.reflectScrolledClipView(s.contentView)
        XCTAssertFalse(thread.messageViews.contains { $0 === focused }, "harness: the focused message is gone")

        let used = tab.handleMarkReadKey(markReadKey(in: window))

        XCTAssertTrue(used, "the key was the tab's")
        XCTAssertTrue(fake.markReadCalls.isEmpty, "marked the conversation (or thread) with the focus gone")
        XCTAssertEqual(thread.noteText, FredSlackConversationWording.focusGone)
    }
}

// MARK: - What app-control reads

final class FredSlackAppControlTests: FredSlackViewTestCase {

    private static let secret = "SECRET-SLACK-TEXT-1f"
    private var secret: String { Self.secret }

    /// A message whose sender, text and file all carry the secret.
    private func secretFrame() throws -> SlackConversationFrame {
        var message = SlackTestFixtures.message(ts: "1796914200.000100", name: "\(secret) sender", text: "\(secret) body")
        message["files"] = [["name": "\(secret) file.pdf", "filetype": "pdf"]]
        return try SlackTestFixtures.frame(messages: [message])
    }

    /// The golden Slack state with every conversation named with the secret.
    private func secretState() throws -> SlackState {
        var object = try SlackTestFixtures.fixtureObjects("slack-state.json")[0]
        var rows = try XCTUnwrap(object["conversations"] as? [[String: Any]])
        for index in rows.indices { rows[index]["name"] = "\(secret) room \(index)" }
        object["conversations"] = rows
        guard case .slackState(let state) = try SlackTestFixtures.decode(object) else {
            throw SlackTestFixtures.Failure(description: "not a slack_state")
        }
        return state
    }

    private func secretView() throws -> FredSlackConversationView {
        let view = makeView()
        load(view, try secretFrame())
        view.beginSeed()
        view.promptText = "\(secret) prompt"
        view.layoutSubtreeIfNeeded()
        return view
    }

    private func secretTab() throws -> (tab: FredSlackTabView, view: FredSlackConversationView) {
        let tab = makeTab(slack: try secretState())
        tab.select(conversationId: "C0GENERAL")
        answer(try secretFrame())
        let view = try XCTUnwrap(tab.conversationView)
        view.beginSeed()
        view.promptText = "\(secret) prompt"
        tab.layoutSubtreeIfNeeded()
        return (tab, view)
    }

    private func middle(_ view: NSView) -> NSPoint {
        view.convert(NSPoint(x: view.bounds.midX, y: view.bounds.midY), to: nil)
    }

    // MARK: Withheld

    func testTheTabAndAConversationAreWithheldRootsReadingAsOneFixedEntry() throws {
        let (tab, view) = try secretTab()

        XCTAssertTrue(AppControlAX.isWithheldRoot(tab))
        XCTAssertTrue(AppControlAX.isWithheldRoot(view))
        for root in [tab, view] as [NSView] {
            XCTAssertTrue(AppControlAX.isWithheld(root, allowsSynthetic: false))
            XCTAssertEqual(AppControlAX.withheldText(for: root), AppControlAX.slackHiddenText)
        }
        XCTAssertEqual(AppControlAX.slackHiddenText, "slack hidden from app-control")
    }

    func testAMessageAndThePromptInsideAConversationAreWithheldToo() throws {
        let view = try secretView()
        let message = try XCTUnwrap(view.messageViews.first)
        var inside: [NSView] = [message, view.promptTextView]
        inside += message.textViews

        for v in inside {
            XCTAssertTrue(AppControlAX.isWithheld(v, allowsSynthetic: false), "\(type(of: v))")
            XCTAssertEqual(AppControlAX.withheldText(for: v), AppControlAX.slackHiddenText, "\(type(of: v))")
            XCTAssertNil(AppControlAX.text(of: v, allowsSynthetic: false), "\(type(of: v)) read its text")
        }
    }

    func testAThreadAndTheTabsListAreWithheldToo() throws {
        let frames = try SlackTestFixtures.goldenFrames()
        let tab = try makeTab()
        tab.select(conversationId: "C0GENERAL")
        answer(frames[0])
        tab.openThread(SlackTestFixtures.parent)
        answer(frames[1])
        let thread = try XCTUnwrap(tab.threadView)

        XCTAssertTrue(AppControlAX.isWithheldRoot(thread))
        XCTAssertTrue(AppControlAX.isWithheld(try XCTUnwrap(thread.messageViews.first), allowsSynthetic: false))
        func cells(_ v: NSView) -> [NSTextField] {
            (v as? NSTextField).map { [$0] } ?? v.subviews.flatMap(cells)
        }
        let listFields = cells(tab).filter { !$0.isDescendant(of: tab.conversationView!) && !$0.isDescendant(of: thread) }
        XCTAssertFalse(listFields.isEmpty, "the walk found no text in the tab's own list")
        for field in listFields {
            XCTAssertTrue(AppControlAX.isWithheld(field, allowsSynthetic: false))
            XCTAssertNil(AppControlAX.text(of: field, allowsSynthetic: false), "the tab's list text is read: \(field.stringValue)")
        }
    }

    func testAQaBuildStaysReadable() throws {
        let view = try secretView()
        let message = try XCTUnwrap(view.messageViews.first)

        XCTAssertFalse(AppControlAX.isWithheld(message, allowsSynthetic: true))
        XCTAssertFalse(AppControlAX.isWithheld(view.promptTextView, allowsSynthetic: true))
        XCTAssertEqual(AppControlAX.text(of: message.body, allowsSynthetic: true), "\(secret) body")
        XCTAssertEqual(AppControlAX.text(of: view.promptTextView, allowsSynthetic: true), "\(secret) prompt")
    }

    // MARK: What the read commands say about a window

    private static let needles = ["secret", "slack", "room", "sender", "body", "file", "prompt", "pdf", "general",
                                  "textview", "textfield", "button", "table", "scroll", "send", "mark", "reload",
                                  "ask", "open", "cancel", "hidden", "message"]

    /// What `tree` prints for `v`: a mirror of `AppControlServer.node`, built from the same `AppControlAX` calls.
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

    private func hitList(_ hits: [AppControlHit]) -> [[String: Any]] {
        hits.map { ["cls": $0.cls, "text": $0.text ?? "", "rect": NSStringFromRect($0.rectInWindow)] }
    }

    /// Everything app-control's read commands say about `window`, as one string: `tree`, `ax`, the accessibility
    /// hits, `find` for a spread of words, and the `hittest` report and `click` reply at each of `points`.
    private func appControlReads(_ window: NSWindow, points: [NSPoint], allowsSynthetic: Bool) throws -> String {
        let content = try XCTUnwrap(window.contentView)
        content.layoutSubtreeIfNeeded()
        var out: [String: Any] = [:]
        out["tree"] = treeNode(content, in: window, allowsSynthetic: allowsSynthetic) ?? [:]
        out["ax"] = AppControlAX.dump(content, 0, allowsSynthetic: allowsSynthetic)
        out["hits"] = hitList(AppControlAX.hits(under: content, in: window, allowsSynthetic: allowsSynthetic))
        var found: [String: Any] = [:]
        // Keyed by position: a needle's own name (e.g. "sender") must not appear in what was "read".
        for (index, needle) in Self.needles.enumerated() {
            found["n\(index)"] = hitList(AppControlAX.matches(needle, in: window, allowsSynthetic: allowsSynthetic))
        }
        out["find"] = found
        var hit: [String: Any] = [:]
        for (index, point) in points.enumerated() {
            hit["report\(index)"] = AppControlHitTest.report(in: window, at: point, allowsSynthetic: allowsSynthetic)
            hit["reply\(index)"] = AppControlAX.hitReply(in: window, at: point, allowsSynthetic: allowsSynthetic)
        }
        out["hittest"] = hit
        guard JSONSerialization.isValidJSONObject(out) else { return "\(out)" }
        let data = try JSONSerialization.data(withJSONObject: out, options: [.sortedKeys, .withoutEscapingSlashes])
        return String(decoding: data, as: UTF8.self)
    }

    private func probePoints(_ tab: FredSlackTabView, _ view: FredSlackConversationView) -> [NSPoint] {
        var points = [middle(tab), middle(view), middle(view.promptTextView)]
        if let message = view.messageViews.first { points += [middle(message), middle(message.body)] }
        return points
    }

    func testNothingOfTheSlackTabOrAConversationIsReadByAppControlInTheRealApp() throws {
        let (tab, view) = try secretTab()
        let window = try XCTUnwrap(tab.window)
        XCTAssertEqual(view.promptText, "\(secret) prompt", "harness: the prompt holds the secret")

        let reads = try appControlReads(window, points: probePoints(tab, view), allowsSynthetic: false)

        XCTAssertFalse(reads.lowercased().contains(secret.lowercased()), "app-control read Slack text: \(reads)")
        for word in ["sender", "pat peer", "partners", "oncall-private"] {
            XCTAssertFalse(reads.lowercased().contains(word), "'\(word)' (a Slack name) was read")
        }
        XCTAssertTrue(reads.contains(AppControlAX.slackHiddenText), "the withheld entry itself is what it reads")
    }

    func testFindNeverNamesSlackTextInTheRealApp() throws {
        let (tab, _) = try secretTab()
        let window = try XCTUnwrap(tab.window)

        for needle in ["secret", "secret-slack-text-1f", "room", "sender", "body", "prompt", "file.pdf", "partners"] {
            XCTAssertTrue(AppControlAX.matches(needle, in: window, allowsSynthetic: false).isEmpty,
                          "find '\(needle)' named something in the Slack tab")
        }
        let slack = AppControlAX.matches("slack", in: window, allowsSynthetic: false)
        XCTAssertFalse(slack.isEmpty, "harness: find does see the withheld entry")
        XCTAssertTrue(slack.allSatisfy { $0.text == AppControlAX.slackHiddenText })
        XCTAssertNil(AppControlAX.firstReportableView(from: try XCTUnwrap(window.contentView), allowsSynthetic: false) { _ in true },
                     "a search by class or title found a view inside the Slack tab")
        XCTAssertNil(AppControlAX.reportable(tab.conversationView?.promptTextView, allowsSynthetic: false))
    }

    func testTheSlackTabInsideTheFredSurfaceIsNotReadByAppControlEither() throws {
        let surface = try makeSurface(slack: try secretState())
        surface.selectTab(.slack)
        surface.slackTabView.select(conversationId: "C0GENERAL")
        answer(try secretFrame())
        let view = try XCTUnwrap(surface.slackTabView.conversationView)
        view.beginSeed()
        view.promptText = "\(secret) prompt"
        let window = try XCTUnwrap(surface.window)

        let reads = try appControlReads(window, points: probePoints(surface.slackTabView, view), allowsSynthetic: false)

        XCTAssertFalse(reads.lowercased().contains(secret.lowercased()), "app-control read Slack text: \(reads)")
        for needle in ["secret", "room", "sender", "body", "prompt"] {
            XCTAssertTrue(AppControlAX.matches(needle, in: window, allowsSynthetic: false).isEmpty, needle)
        }
        let reported = AppControlAX.reportable(view.promptTextView, allowsSynthetic: false)
        XCTAssertTrue(reported == nil || !(reported!.isDescendant(of: surface.slackTabView)),
                      "a reply may name a view inside the Slack tab")
    }

    func testAQaBuildReadsTheSlackTabForItsLiveScript() throws {
        let (tab, view) = try secretTab()
        let window = try XCTUnwrap(tab.window)

        let reads = try appControlReads(window, points: probePoints(tab, view), allowsSynthetic: true)

        XCTAssertTrue(reads.contains("\(secret) body"), "QA tree reads the message text")
        XCTAssertTrue(reads.contains("\(secret) room"), "QA tree reads the tab's list")
        XCTAssertFalse(AppControlAX.matches("secret", in: window, allowsSynthetic: true).isEmpty, "QA find finds it")
    }
}

// MARK: - The text menu

final class FredSlackTextMenuTests: FredSlackViewTestCase {

    private func rightClick(in window: NSWindow) -> NSEvent {
        NSEvent.mouseEvent(with: .rightMouseDown, location: NSPoint(x: 5, y: 5), modifierFlags: [], timestamp: gateNow,
                           windowNumber: window.windowNumber, context: nil, eventNumber: 7, clickCount: 1, pressure: 1)!
    }

    /// Every item title in `menu`, its submenus too.
    private func allTitles(_ menu: NSMenu) -> [String] {
        menu.items.flatMap { item -> [String] in
            [item.title] + (item.submenu.map(allTitles) ?? [])
        }
    }

    private let forbidden = ["search", "google", "share", "service", "look up", "translate", "spelling", "grammar",
                             "substitution", "transformation", "speech", "writing tools", "autofill", "font",
                             "layout", "inspect", "open", "link", "quick look"]

    private func assertNothingForbidden(_ menu: NSMenu, _ what: String, file: StaticString = #filePath, line: UInt = #line) {
        for title in allTitles(menu).map({ $0.lowercased() }) {
            for word in forbidden {
                XCTAssertFalse(title.contains(word), "\(what): '\(title)' is offered", file: file, line: line)
            }
        }
        XCTAssertFalse(menu.allowsContextMenuPlugIns, "\(what): other apps' context-menu plug-ins may add items",
                       file: file, line: line)
    }

    func testAMessageBodyOffersCopyAndSelectAllAndNothingElse() throws {
        let view = try makeLoadedView()
        let window = try XCTUnwrap(view.window)
        XCTAssertFalse(view.messageViews.isEmpty)

        for message in view.messageViews {
            let menu = try XCTUnwrap(message.body.menu(for: rightClick(in: window)))
            XCTAssertEqual(menu.items.map(\.title), ["Copy", "Select All"])
            assertNothingForbidden(menu, "a message body")
        }
    }

    func testThePromptWhileConfirmingOffersCutCopyPasteAndSelectAllOnly() throws {
        let view = try makeLoadedView()
        view.beginSeed()
        let window = try XCTUnwrap(view.window)
        let prompt = try XCTUnwrap(view.promptTextView as? FredPromptTextView)

        let menu = try XCTUnwrap(prompt.menu(for: rightClick(in: window)))

        XCTAssertEqual(menu.items.map(\.title), ["Cut", "Copy", "Paste", "Select All"])
        assertNothingForbidden(menu, "the prompt")
    }

    func testTheSenderLineOffersNoMenu() throws {
        let view = try makeLoadedView()
        let window = try XCTUnwrap(view.window)
        let senderLines = view.messageViews.compactMap { $0.textViews.first }
        XCTAssertFalse(senderLines.isEmpty)

        for header in senderLines {
            let menu = header.menu(for: rightClick(in: window))
            XCTAssertTrue(menu == nil || menu!.items.isEmpty, "the sender line offered \(String(describing: menu?.items.map(\.title)))")
        }
    }

    func testNoTextViewOfAMessageIsAServicesRequestorOrAQuickLookTarget() throws {
        let view = try makeLoadedView()
        view.beginSeed()
        let window = try XCTUnwrap(view.window)
        let event = rightClick(in: window)
        var textViews = view.messageViews.flatMap(\.textViews)
        textViews.append(view.promptTextView)

        for textView in textViews {
            XCTAssertNil(textView.validRequestor(forSendType: .string, returnType: nil), "\(type(of: textView)): Services / Share")
            XCTAssertNil(textView.validRequestor(forSendType: .string, returnType: .string))
            textView.quickLook(with: event)   // the three-finger tap: nothing happens
        }
        for message in view.messageViews {
            message.body.showDefinition(for: NSAttributedString(string: "x"), at: .zero)   // Look Up: nothing happens
        }
    }

    func testEveryTextViewTheConversationDrawsHasOneOfTheseMenus() throws {
        let frames = try SlackTestFixtures.goldenFrames()
        let tab = try makeTab()
        tab.select(conversationId: "C0GENERAL")
        answer(frames[0])
        tab.openThread(SlackTestFixtures.parent)
        answer(frames[1])
        let window = try XCTUnwrap(tab.window)

        func textViews(_ v: NSView) -> [NSTextView] {
            (v as? NSTextView).map { [$0] } ?? v.subviews.flatMap(textViews)
        }
        let found = textViews(tab)
        XCTAssertGreaterThan(found.count, 4)
        for textView in found {
            let titles = textView.menu(for: rightClick(in: window))?.items.map(\.title) ?? []
            let allowed = textView is FredPromptTextView ? FredSlackTextMenu.editableTitles : FredSlackTextMenu.readOnlyTitles
            XCTAssertTrue(titles.isEmpty || titles == allowed, "\(type(of: textView)) offered \(titles)")
        }
    }

    func testAPromptEditorThatDoesNotLimitItsMenuKeepsItsNormalMenu() throws {
        // FredDetailView's prompt: unchanged.
        let window = GestureFixtures.offscreenWindow()
        windows.append(window)
        let editor = FredPromptTextView(frame: NSRect(x: 0, y: 0, width: 300, height: 80))
        window.contentView?.addSubview(editor)
        XCTAssertFalse(editor.limitsMenu)

        let menu = editor.menu(for: rightClick(in: window))

        XCTAssertNotEqual(menu?.items.map(\.title), ["Cut", "Copy", "Paste", "Select All"],
                          "the restricted menu leaked into every prompt")
        XCTAssertNotNil(menu, "a normal text view still has its menu")
        XCTAssertTrue(editor.limitsMenu == false)
    }
}

// MARK: - Reload and "as of"

final class FredSlackReloadTests: FredSlackViewTestCase {

    private func asOf(_ date: Date) -> String { "as of \(FredPresentation.clockText(date, in: zone))" }

    func testAfterLoadingTheViewSaysWhenTheMessagesWereLoaded() throws {
        let clock = SlackTestClock()
        let view = makeView(clock: clock.read)
        XCTAssertEqual(view.asOfText, "", "nothing is claimed before anything has loaded")

        load(view, try SlackTestFixtures.goldenFrames()[0])

        XCTAssertEqual(view.asOfText, asOf(SlackTestFixtures.t0))
        XCTAssertTrue(view.asOfText.hasPrefix("as of "))
    }

    func testAPersonsReloadAsksForTheNewestPageAgainAndRefreshesAsOf() throws {
        let clock = SlackTestClock()
        let view = makeView(clock: clock.read)
        let frame = try SlackTestFixtures.goldenFrames()[0]
        load(view, frame)
        let asked = fake.conversationCalls.count
        clock.advance(30 * 60)

        click(view.reloadButton)

        XCTAssertEqual(fake.conversationCalls.count, asked + 1)
        XCTAssertNil(fake.conversationCalls.last?.before, "Reload asks for the newest page")
        XCTAssertEqual(fake.conversationCalls.last?.conversation, "C0GENERAL")
        XCTAssertEqual(view.asOfText, asOf(SlackTestFixtures.t0), "still the old time until the new page arrives")

        answer(frame)

        XCTAssertEqual(view.asOfText, asOf(SlackTestFixtures.t0.addingTimeInterval(30 * 60)))
        XCTAssertNotEqual(view.asOfText, asOf(SlackTestFixtures.t0))
    }

    func testReloadFromAnAccessibilityPressAProgrammaticClickOrAppControlAsksForNothing() throws {
        let view = try makeLoadedView()
        let asked = fake.conversationCalls.count

        _ = view.reloadButton.accessibilityPerformPress()   // VoiceOver is off
        view.reloadButton.performClick(nil)
        let marked = try GestureFixtures.marked(GestureFixtures.mouse(.leftMouseUp, in: try XCTUnwrap(view.window), timestamp: gateNow))
        view.reloadButton.whileHandling(marked) { view.reloadButton.performClick(nil) }

        XCTAssertEqual(fake.conversationCalls.count, asked, "a Reload that no person pressed went to Slack")
    }

    func testReloadNeverMarksAnythingRead() throws {
        let view = try makeLoadedView()

        click(view.reloadButton)
        answer(try SlackTestFixtures.goldenFrames()[0])
        _ = view.reloadButton.accessibilityPerformPress()
        click(view.reloadButton)

        XCTAssertTrue(fake.markReadCalls.isEmpty)
    }

    func testReloadReplacesTheMessagesWithTheNewestPage() throws {
        let view = try makeLoadedView()
        let newer = try SlackTestFixtures.frame(messages: [SlackTestFixtures.message(ts: "1796914900.000100", text: "brand new")])

        click(view.reloadButton)
        answer(newer)

        XCTAssertEqual(view.messageViews.map(\.bodyText), ["brand new"])
    }
}

// MARK: - A request nobody answers

final class FredSlackUnansweredRequestTests: FredSlackViewTestCase {

    private let timeout: TimeInterval = 30

    func testBeforeTheTimeoutHasElapsedTheViewKeepsWaiting() throws {
        let clock = SlackTestClock()
        let view = makeView(clock: clock.read, loadTimeout: timeout)
        view.load()
        clock.advance(timeout - 1)

        view.checkLoadTimeout()

        XCTAssertEqual(view.statusText, "Loading…")
        answer(try SlackTestFixtures.goldenFrames()[0])
        XCTAssertEqual(view.messageViews.count, 4, "a timely answer is taken")
    }

    func testAnUnansweredRequestGivesUpAndALateAnswerIsIgnored() throws {
        let clock = SlackTestClock()
        let view = makeView(clock: clock.read, loadTimeout: timeout)
        view.load()
        clock.advance(timeout + 1)

        view.checkLoadTimeout()

        XCTAssertEqual(view.statusText, "Couldn't load this conversation.")
        answer(try SlackTestFixtures.goldenFrames()[0], call: 0)   // too late
        XCTAssertEqual(view.messageViews.count, 0)
        XCTAssertEqual(view.rowCount, 0)
        XCTAssertEqual(view.statusText, "Couldn't load this conversation.")
    }

    func testAfterGivingUpAPersonsReloadLoadsTheConversation() throws {
        let clock = SlackTestClock()
        let view = makeView(clock: clock.read, loadTimeout: timeout)
        let frame = try SlackTestFixtures.goldenFrames()[0]
        view.load()
        clock.advance(timeout + 1)
        view.checkLoadTimeout()

        click(view.reloadButton)
        XCTAssertEqual(fake.conversationCalls.count, 2)
        answer(frame)

        XCTAssertEqual(view.messageViews.count, 4)
        XCTAssertEqual(view.statusText, "")
    }

    func testATimedOutReloadKeepsTheMessagesAndSaysItCouldNotReload() throws {
        let clock = SlackTestClock()
        let view = makeView(clock: clock.read, loadTimeout: timeout)
        let frame = try SlackTestFixtures.goldenFrames()[0]
        load(view, frame)
        let shownAsOf = view.asOfText
        click(view.reloadButton)
        clock.advance(timeout + 1)

        view.checkLoadTimeout()

        XCTAssertEqual(view.statusText, "Couldn't reload this conversation.")
        XCTAssertEqual(view.messageViews.count, 4, "the messages stay")
        XCTAssertEqual(view.asOfText, shownAsOf, "they are still as of the earlier load")

        let late = try SlackTestFixtures.frame(messages: [SlackTestFixtures.message(ts: "1796914900.000100", text: "too late")])
        answer(late)
        XCTAssertEqual(view.messageViews.count, 4, "a late answer replaced them")
        XCTAssertFalse(view.messageViews.contains { $0.bodyText == "too late" })
    }

    func testCheckingTheTimeoutWhenNothingIsOutChangesNothing() throws {
        let clock = SlackTestClock()
        let view = makeView(clock: clock.read, loadTimeout: timeout)
        load(view, try SlackTestFixtures.goldenFrames()[0])
        clock.advance(timeout * 10)

        view.checkLoadTimeout()

        XCTAssertEqual(view.statusText, "")
        XCTAssertEqual(view.messageViews.count, 4)
    }
}

// MARK: - Open in Slack at open time

final class FredSlackOpenInSlackAtOpenTimeTests: FredSlackViewTestCase {

    private let enterprise = SlackWorkspace(name: "Grid", domain: "x.enterprise", teamId: "T0GRID")

    func testTheNormalOpenInSlackFlowsStillOpenTheWorkspacesOwnLinks() throws {
        let frames = try SlackTestFixtures.goldenFrames()
        let view = try makeLoadedView()

        click(view.openButton)
        view.openMessageInSlack(frames[0].messages[0])

        XCTAssertEqual(fake.openedSlack.map(\.absoluteString), [
            "slack://channel?team=T0SAMPLE&id=C0GENERAL",
            "https://sample-workspace.slack.com/archives/C0GENERAL/p1796914200000100",
        ])
        for url in fake.openedSlack { XCTAssertTrue(FredSlackLinks.isSlackDeepLink(url, workspace: SlackTestFixtures.workspace)) }
    }

    func testAnEnterpriseGridWorkspaceOpensNoWebLinkForAMessageOrAThread() throws {
        let frames = try SlackTestFixtures.goldenFrames()
        let conversation = makeView(workspace: enterprise)
        load(conversation, frames[0])
        let thread = makeView(threadTs: SlackTestFixtures.parent, workspace: enterprise)
        load(thread, frames[1])

        conversation.openMessageInSlack(frames[0].messages[0])
        thread.openMessageInSlack(frames[1].messages[1])
        thread.openInSlack()
        click(thread.openButton)

        XCTAssertFalse(thread.openButton.isEnabled, "a thread has only an https link, and there is none for this host")
        XCTAssertTrue(fake.openedSlack.isEmpty, "opened \(fake.openedSlack)")
    }

    func testAnEnterpriseGridConversationOpensOnlyItsOwnTeamsSlackAppLink() throws {
        let frames = try SlackTestFixtures.goldenFrames()
        let conversation = makeView(workspace: enterprise)
        load(conversation, frames[0])

        conversation.openInSlack()

        for url in fake.openedSlack {
            XCTAssertEqual(url.absoluteString, "slack://channel?team=T0GRID&id=C0GENERAL")
        }
    }

    func testAfterTheWorkspaceChangesLinksAreCheckedAgainstTheNewOne() throws {
        let frames = try SlackTestFixtures.goldenFrames()
        let view = try makeLoadedView()
        var next = view.context
        next.workspace = SlackWorkspace(name: "Other", domain: "other-ws", teamId: "T0OTHER")
        view.update(next)

        view.openMessageInSlack(frames[0].messages[0])
        view.openInSlack()

        XCTAssertEqual(fake.openedSlack.map(\.absoluteString), [
            "https://other-ws.slack.com/archives/C0GENERAL/p1796914200000100",
            "slack://channel?team=T0OTHER&id=C0GENERAL",
        ])
        for url in fake.openedSlack {
            XCTAssertFalse(FredSlackLinks.isSlackDeepLink(url, workspace: SlackTestFixtures.workspace))
        }
    }
}

// MARK: - ⌘⇧M and windows

final class FredSlackMarkReadKeyWindowTests: FredSlackViewTestCase {

    private func sent() -> [String] { fake.markReadCalls.map { "\($0.conversation)|\($0.threadTs ?? "-")|\($0.upToTs)" } }

    private func loadedTab(in window: NSWindow? = nil) throws -> FredSlackTabView {
        let tab = makeTab(slack: try SlackTestFixtures.slackState("slack-state.json"), in: window)
        tab.select(conversationId: "C0GENERAL")
        answer(try SlackTestFixtures.goldenFrames()[0])
        return tab
    }

    func testAKeyTypedInAnotherWindowIsNotTheTabsAndFallsThrough() throws {
        let tab = try loadedTab()
        let other = GestureFixtures.offscreenWindow()
        windows.append(other)

        XCTAssertFalse(tab.handleMarkReadKey(markReadKey(in: other)), "another window's ⌘⇧M was swallowed")

        XCTAssertEqual(sent(), [])
    }

    func testAKeyIsNotTheTabsWhileTheTabIsHidden() throws {
        let tab = try loadedTab()
        let window = try XCTUnwrap(tab.window)
        XCTAssertTrue(tab.handleMarkReadKey(markReadKey(in: window)), "harness: it is the tab's key while visible")
        fake.markReadCalls[0].done(SlackResult(requestId: "r", op: .markRead, ok: true))
        fake.markReadCalls = []

        tab.isHidden = true

        XCTAssertFalse(tab.handleMarkReadKey(markReadKey(in: window)), "a hidden tab swallowed ⌘⇧M")
        XCTAssertEqual(sent(), [])
    }

    func testAKeyIsNotTheTabsWhenItsWindowIsNotTheKeyWindow() throws {
        let plain = GestureFixtures.offscreenWindow(size: NSSize(width: 900, height: 500))
        windows.append(plain)
        let tab = try loadedTab(in: plain)
        XCTAssertFalse(plain.isKeyWindow, "harness: a plain borderless window is never key")

        XCTAssertFalse(tab.handleMarkReadKey(markReadKey(in: plain)), "a window that is not key had ⌘⇧M swallowed")

        XCTAssertEqual(sent(), [])
    }

    func testAStaleKeyInTheTabsOwnWindowIsStillSwallowedAndMarksNothing() throws {
        let tab = try loadedTab()
        let window = try XCTUnwrap(tab.window)

        let used = tab.handleMarkReadKey(markReadKey(in: window, timestamp: gateNow - 5))

        XCTAssertTrue(used, "the key was the tab's; it just was not a person's")
        XCTAssertEqual(sent(), [])
    }

    // MARK: Through the surface

    private func surfaceKey(in window: NSWindow, timestamp: TimeInterval = ProcessInfo.processInfo.systemUptime) -> NSEvent {
        NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [.command, .shift], timestamp: timestamp,
                         windowNumber: window.windowNumber, context: nil, characters: "M",
                         charactersIgnoringModifiers: "m", isARepeat: false, keyCode: 46)!
    }

    private func openSlackTab(_ surface: FredSurfaceView) throws {
        surface.selectTab(.slack)
        surface.slackTabView.select(conversationId: "C0GENERAL")
        answer(try SlackTestFixtures.goldenFrames()[0])
    }

    func testTheSurfaceDoesNotSwallowAKeyFromAnotherWindow() throws {
        let surface = try makeSurface(slack: try SlackTestFixtures.slackState("slack-state.json"))
        try openSlackTab(surface)
        let other = GestureFixtures.offscreenWindow()
        windows.append(other)

        XCTAssertFalse(surface.performKeyEquivalent(with: surfaceKey(in: other)))

        XCTAssertEqual(sent(), [])
    }

    func testTheSurfaceDoesNotSwallowAKeyWhileItsSlackTabIsHidden() throws {
        let surface = try makeSurface(slack: try SlackTestFixtures.slackState("slack-state.json"))
        try openSlackTab(surface)
        let window = try XCTUnwrap(surface.window)
        surface.slackTabView.isHidden = true

        XCTAssertFalse(surface.performKeyEquivalent(with: surfaceKey(in: window)))

        XCTAssertEqual(sent(), [])
    }

    func testTheSurfaceDoesNotSwallowAKeyWhenItsWindowIsNotTheKeyWindow() throws {
        let surface = try makeSurface(slack: try SlackTestFixtures.slackState("slack-state.json"), keyWindow: false)
        try openSlackTab(surface)
        let window = try XCTUnwrap(surface.window)
        XCTAssertFalse(window.isKeyWindow, "harness: a plain borderless window is never key")

        XCTAssertFalse(surface.performKeyEquivalent(with: surfaceKey(in: window)))

        XCTAssertEqual(sent(), [])
    }

    func testTheSurfaceSwallowsAStaleKeyInItsOwnWindowAndMarksNothing() throws {
        let surface = try makeSurface(slack: try SlackTestFixtures.slackState("slack-state.json"))
        try openSlackTab(surface)
        let window = try XCTUnwrap(surface.window)

        let used = surface.performKeyEquivalent(with: surfaceKey(in: window, timestamp: ProcessInfo.processInfo.systemUptime - 5))

        XCTAssertTrue(used)
        XCTAssertEqual(sent(), [])
    }
}

// MARK: - Source scans

final class FredSlackSourceScanTests: XCTestCase {

    private func source(_ name: String) throws -> String {
        let root = URL(fileURLWithPath: #filePath)   // …/macOS/NostromoTests/FredSlackConversationFixupTests.swift
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        return try String(contentsOf: root.appendingPathComponent("macOS/Nostromo/UI/Views/\(name)"), encoding: .utf8)
    }

    /// `text` with block comments and `//` comments (doc comments too) cut out; a `//` inside a string literal stays.
    private func codeOnly(_ text: String) -> String {
        let noBlocks = text.replacingOccurrences(of: #"/\*[\s\S]*?\*/"#, with: "", options: .regularExpression)
        return noBlocks.components(separatedBy: "\n").map { line -> String in
            var inString = false
            var previous: Character?
            var out = ""
            var chars = line.makeIterator()
            while let c = chars.next() {
                if c == "\"", previous != "\\" { inString.toggle() }
                if !inString, c == "/", previous == "/" {
                    out.removeLast()
                    break
                }
                out.append(c)
                previous = c
            }
            return out
        }.joined(separator: "\n")
    }

    func testTheSlackViewsNeverFetchLoadOrRenderAnythingFromOutsideTheApp() throws {
        let names = ["FredSlackConversationView.swift", "FredSlackSegments.swift", "FredSlackLinks.swift", "FredSlackTabView.swift"]
        let forbidden = ["NSImage(contentsOf", "URLSession", "WKWebView", "NSAttributedString(html", ".documentType",
                         "NSImage(byReferencing", "Data(contentsOf"]
        for name in names {
            let code = codeOnly(try source(name))
            XCTAssertGreaterThan(code.count, 500, "\(name) was not read")
            for token in forbidden {
                XCTAssertFalse(code.contains(token), "\(name) uses \(token)")
            }
        }
    }

    func testTheCommentStripperKeepsCodeAndDropsComments() {
        let sample = "let a = 1 // URLSession here\n/// WKWebView docs\nlet b = \"https://x.test\" // tail\n/* Data(contentsOf */ let c = 3"
        let code = codeOnly(sample)
        XCTAssertFalse(code.contains("URLSession"))
        XCTAssertFalse(code.contains("WKWebView"))
        XCTAssertFalse(code.contains("Data(contentsOf"))
        XCTAssertTrue(code.contains("https://x.test"))
        XCTAssertTrue(code.contains("let c = 3"))
    }
}
