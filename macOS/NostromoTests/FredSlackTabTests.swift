import XCTest
import AppKit
import Combine
import NostromoKit

// Behavioural spec for Fred's Slack tab (job S1e): the words and action for each Slack state, the
// workspace line, the three-section conversation list, signing out, and how a Slack row in "Needs you"
// opens the tab on its conversation.
//
// Three layers: the pure presentation (`FredSlackTabModel`), the tab view driven through its public API
// and read through its read-only hooks and accessibility identifiers, and the Fred surface for the
// Needs you integration. Frames are the daemon's goldens (`tests/fixtures/fred/`, synthetic data only).
// Time is injected: "now" is 2026-12-10T15:00:00Z = 9:00 am in America/Chicago; the goldens were checked
// at 14:59:50Z (8:59 am). Nothing here touches the network, the Keychain, the clock or `~/.mother`.

final class FredSlackTabTests: XCTestCase {

    private static let chicago = TimeZone(identifier: "America/Chicago")!
    private static let t0 = ISO8601DateFormatter().date(from: "2026-12-10T15:00:00Z")!
    private let zone = FredSlackTabTests.chicago
    private let now = FredSlackTabTests.t0

    // MARK: - Fixtures and builders

    private func fixtureObject(_ name: String) throws -> [String: Any] {
        let root = URL(fileURLWithPath: #filePath)   // …/macOS/NostromoTests/FredSlackTabTests.swift
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let data = try Data(contentsOf: root.appendingPathComponent("tests/fixtures/fred/\(name)"))
        return try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
    }

    private func frame(_ name: String) throws -> ServerMsg {
        let object = try fixtureObject(name)
        let raw = try JSONSerialization.data(withJSONObject: object)
        return NostromodClient(socketPath: "/dev/null").decode(type_: object["type"] as! String, json: object, raw: raw)
    }

    private func slackState(_ name: String) throws -> SlackState {
        guard case .slackState(let s) = try frame(name) else { throw XCTSkip("\(name) is not a slack_state") }
        return s
    }

    /// Frame `index` of a fixture file that holds an array of frames.
    private func fixtureObject(_ name: String, index: Int) throws -> [String: Any] {
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let data = try Data(contentsOf: root.appendingPathComponent("tests/fixtures/fred/\(name)"))
        let array = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [[String: Any]])
        return array[index]
    }

    private func slackConversation(_ object: [String: Any]) throws -> SlackConversationFrame? {
        let raw = try JSONSerialization.data(withJSONObject: object)
        let msg = NostromodClient(socketPath: "/dev/null").decode(type_: object["type"] as! String, json: object, raw: raw)
        if case .slackConversation(let f) = msg { return f }
        return nil
    }

    private func status(_ state: FredSourceState, _ reason: FredStateReason? = nil) -> FredSourceStatus {
        FredSourceStatus(source: .slack, state: state, checkedAt: Self.t0, hasData: true, reason: reason)
    }

    private func conv(_ id: String, _ kind: SlackConvKind, _ name: String, _ section: SlackSection,
                      unread: Int = 0, mentions: Int = 0, ext: Bool = false) -> SlackConversationRow {
        SlackConversationRow(id: id, kind: kind, name: name, isExtShared: ext, unread: unread, mentions: mentions,
                             section: section)
    }

    private let workspace = SlackWorkspace(name: "Sample Workspace", domain: "sample-workspace", teamId: "T0SAMPLE")
    private let me = SlackMe(userId: "U0SAMPLEME", name: "Sam Sample")

    private func model(_ state: SlackState?, source: FredSourceStatus? = nil) -> FredSlackTabModel {
        FredSlackTabModel(state: state, source: source, in: zone, now: now)
    }

    // MARK: - The model: words and actions for each state

    func testEachSlackStateHasItsWordsAndItsAction() {
        struct Case { let state: FredSourceState; let reason: FredStateReason?; let words: String; let action: FredStateWording.SlackAction? }
        let cases: [Case] = [
            Case(state: .notSetUp, reason: nil, words: "Slack isn't connected", action: .connect),
            Case(state: .notSetUp, reason: .unsupported, words: "Slack isn't available on this Mac", action: nil),
            Case(state: .signedOut, reason: .signInEnded, words: "Slack sign-in ended", action: .signIn),
            Case(state: .signedOut, reason: .keychainDenied,
                 words: "Nostromo can't read the Slack sign-in from the Keychain", action: .tryAgain),
            Case(state: .signedOut, reason: nil, words: "Sign in to Slack", action: .signIn),
            Case(state: .liveOff, reason: .socketModeOff,
                 words: "Live updates off · Socket Mode is off in the Slack app's settings · checking every minute", action: .retry),
            Case(state: .liveOff, reason: .appTokenInvalid,
                 words: "Live updates off · the app-level token was revoked", action: .signIn),
            Case(state: .live, reason: nil, words: "Live", action: nil),
            Case(state: .checked, reason: nil, words: "Checked 9:00 am", action: nil),
        ]
        for c in cases {
            let m = model(SlackState(status: status(c.state, c.reason)))
            XCTAssertEqual(m.words, c.words, "\(c.state) \(String(describing: c.reason))")
            XCTAssertEqual(m.action, c.action, "\(c.state) \(String(describing: c.reason))")
        }
    }

    func testElsewhereNamesTheHostAndOffersNothing() {
        let m = model(SlackState(status: status(.notSetUp, .elsewhere), elsewhereHost: "kobe"))
        XCTAssertEqual(m.words, "Slack is on kobe")
        XCTAssertNil(m.action)
        XCTAssertFalse(m.isSignedIn)
    }

    func testTheButtonsWordsAreConnectSignInRetryAndTryAgain() {
        XCTAssertEqual(FredSlackTabModel.actionTitle(.connect), "Connect Slack…")
        XCTAssertEqual(FredSlackTabModel.actionTitle(.signIn), "Sign in…")
        XCTAssertEqual(FredSlackTabModel.actionTitle(.retry), "Retry")
        XCTAssertEqual(FredSlackTabModel.actionTitle(.tryAgain), "Try again")
    }

    func testWithNoStateAndNoSourceTheTabSaysSlackIsNotSetUpAndOffersNothing() {
        let m = model(nil, source: nil)
        XCTAssertEqual(m.words, "Slack isn't set up on this Mac")
        XCTAssertNil(m.action)
        XCTAssertTrue(m.items.isEmpty)
        XCTAssertNil(m.workspaceLine)
        XCTAssertFalse(m.isSignedIn)
    }

    func testWithASourceButNoStateFrameTheTabUsesTheSourcesWordsAndOffersNothing() {
        let m = model(nil, source: status(.notSetUp))
        XCTAssertEqual(m.words, "Slack isn't connected")
        XCTAssertNil(m.action, "a daemon not speaking Slack frames cannot take a sign-in")
        XCTAssertTrue(m.items.isEmpty)

        let checked = model(nil, source: status(.checked))
        XCTAssertEqual(checked.words, "Checked 9:00 am")
        XCTAssertNil(checked.action)
    }

    // MARK: - The model: workspace line and Mark read note

    func testSignedInShowsTheWorkspaceLine() throws {
        let m = model(try slackState("slack-state.json"))
        XCTAssertEqual(m.workspaceLine, "Sample Workspace · Signed in as you")
        XCTAssertTrue(m.isSignedIn)
        XCTAssertEqual(m.words, "Checked 8:59 am")
        XCTAssertNil(m.action)
    }

    func testNoWorkspaceLineWhenNotSignedIn() {
        for (state, reason) in [(FredSourceState.signedOut, FredStateReason.signInEnded), (.notSetUp, .elsewhere)] {
            let m = model(SlackState(status: status(state, reason), workspace: workspace, me: me, elsewhereHost: "kobe"))
            XCTAssertNil(m.workspaceLine, "\(state)")
            XCTAssertFalse(m.isSignedIn, "\(state)")
        }
    }

    func testTheMarkReadNoteAppearsOnlyWhenSignedInAndMarkReadIsUnavailable() {
        let note = "Slack's mark-as-read needs another permission for the Nostromo Fred app"
        let unavailable = model(SlackState(status: status(.checked), workspace: workspace, me: me, markReadAvailable: false))
        XCTAssertEqual(unavailable.markReadNote, note)
        let available = model(SlackState(status: status(.checked), workspace: workspace, me: me, markReadAvailable: true))
        XCTAssertNil(available.markReadNote)
        let signedOut = model(SlackState(status: status(.signedOut, .signInEnded), markReadAvailable: false))
        XCTAssertNil(signedOut.markReadNote, "nothing to say about a sign-in that is not there")
    }

    // MARK: - The model: the list

    private func titles(_ items: [FredSlackTabModel.Item]) -> [String] {
        items.map {
            switch $0 {
            case .header(let t): return "# \(t)"
            case .conversation(let c): return c.id
            }
        }
    }

    func testTheListHasDirectMessagesThenUnreadChannelsThenChannelsInTheDaemonsOrder() throws {
        let m = model(try slackState("slack-state.json"))
        XCTAssertEqual(titles(m.items), ["# Direct messages", "M0TRIO", "D0PAT",
                                         "# Unread channels", "C0SHARED", "G0ONCALL",
                                         "# Channels", "C0GENERAL"])
    }

    func testSectionsAreOrderedByKindEvenWhenTheDaemonSendsThemShuffledAndRowsKeepTheirOrderInside() {
        let state = SlackState(status: status(.live), workspace: workspace, me: me, conversations: [
            conv("C2", .public, "two", .channels), conv("U2", .public, "u-two", .unread),
            conv("D2", .im, "Two", .dms), conv("C1", .public, "one", .channels),
            conv("D1", .im, "One", .dms), conv("U1", .private, "u-one", .unread),
        ])
        XCTAssertEqual(titles(model(state).items), ["# Direct messages", "D2", "D1",
                                                    "# Unread channels", "U2", "U1",
                                                    "# Channels", "C2", "C1"])
    }

    func testEmptySectionsAreLeftOutWithTheirHeaders() {
        let onlyChannels = SlackState(status: status(.live), workspace: workspace, me: me,
                                      conversations: [conv("C1", .public, "one", .channels)])
        XCTAssertEqual(titles(model(onlyChannels).items), ["# Channels", "C1"])
        let dmsAndChannels = SlackState(status: status(.live), workspace: workspace, me: me,
                                        conversations: [conv("D1", .im, "One", .dms), conv("C1", .public, "one", .channels)])
        XCTAssertEqual(titles(model(dmsAndChannels).items), ["# Direct messages", "D1", "# Channels", "C1"])
        XCTAssertTrue(model(SlackState(status: status(.live), workspace: workspace, me: me)).items.isEmpty)
    }

    func testAStateThatIsNotSignedInShowsNoListEvenIfTheFrameCarriedConversations() {
        let rows = [conv("D1", .im, "One", .dms, unread: 1), conv("C1", .public, "one", .channels)]
        let notSignedIn: [SlackState] = [
            SlackState(status: status(.signedOut, .signInEnded), workspace: workspace, me: me, conversations: rows),
            SlackState(status: status(.signedOut), workspace: workspace, me: me, conversations: rows),
            SlackState(status: status(.notSetUp), workspace: workspace, me: me, conversations: rows),
            SlackState(status: status(.notSetUp, .elsewhere), workspace: workspace, me: me, elsewhereHost: "kobe",
                       conversations: rows),
        ]
        for state in notSignedIn {
            let m = model(state)
            XCTAssertTrue(m.items.isEmpty, "\(state.status.state) \(String(describing: state.status.reason))")
            XCTAssertNil(m.workspaceLine)
        }
    }

    func testAStateThatIsLiveOffStillShowsItsList() {
        let state = SlackState(status: status(.liveOff, .socketModeOff), workspace: workspace, me: me,
                               conversations: [conv("C1", .public, "one", .channels)])
        XCTAssertEqual(titles(model(state).items), ["# Channels", "C1"])
    }

    // MARK: - The model: one row

    func testDirectMessagesShowTheirNamesAndChannelsShowAHashAndName() {
        XCTAssertEqual(FredSlackTabModel.displayName(conv("D1", .im, "Pat Peer", .dms)), "Pat Peer")
        XCTAssertEqual(FredSlackTabModel.displayName(conv("M1", .mpim, "Pat, Olive, Sam", .dms)), "Pat, Olive, Sam")
        XCTAssertEqual(FredSlackTabModel.displayName(conv("C1", .public, "general", .channels)), "#general")
        XCTAssertEqual(FredSlackTabModel.displayName(conv("G1", .private, "oncall-private", .unread)), "#oncall-private")
    }

    func testOnlyPrivateChannelsAreMarkedPrivate() {
        XCTAssertTrue(FredSlackTabModel.isPrivate(conv("G1", .private, "x", .channels)))
        XCTAssertFalse(FredSlackTabModel.isPrivate(conv("C1", .public, "x", .channels)))
        XCTAssertFalse(FredSlackTabModel.isPrivate(conv("D1", .im, "x", .dms)))
    }

    func testTheBadgesShowCountsOnlyWhenThereAreSome() {
        let busy = conv("C1", .public, "x", .unread, unread: 7, mentions: 2)
        XCTAssertEqual(FredSlackTabModel.mentionBadge(busy), "@2")
        XCTAssertEqual(FredSlackTabModel.unreadPill(busy), "7")
        let quiet = conv("C2", .public, "x", .channels)
        XCTAssertNil(FredSlackTabModel.mentionBadge(quiet))
        XCTAssertNil(FredSlackTabModel.unreadPill(quiet))
    }

    func testASpokenLabelNamesTheConversationItsUnreadAndItsMentionsLeavingOutZeros() {
        XCTAssertEqual(FredSlackTabModel.spokenLabel(conv("D1", .im, "Pat Peer", .dms, unread: 2)), "Pat Peer, 2 unread")
        XCTAssertEqual(FredSlackTabModel.spokenLabel(conv("C1", .public, "general", .channels)), "#general")
        XCTAssertEqual(FredSlackTabModel.spokenLabel(conv("C1", .public, "x", .unread, unread: 3, mentions: 2)),
                       "#x, 3 unread, 2 mentions")
        XCTAssertEqual(FredSlackTabModel.spokenLabel(conv("C1", .public, "x", .unread, mentions: 2)), "#x, 2 mentions")
        XCTAssertEqual(FredSlackTabModel.spokenLabel(conv("C1", .public, "x", .unread, unread: 1, mentions: 1)),
                       "#x, 1 unread, 1 mention")
    }

    func testASpokenLabelSaysPrivateAndExternal() {
        let priv = FredSlackTabModel.spokenLabel(conv("G1", .private, "oncall", .unread, unread: 5, mentions: 1))
        XCTAssertTrue(priv.hasPrefix("#oncall"), priv)
        XCTAssertTrue(priv.contains("private"), priv)
        XCTAssertTrue(priv.contains("5 unread"), priv)
        XCTAssertTrue(priv.contains("1 mention"), priv)
        let ext = FredSlackTabModel.spokenLabel(conv("C1", .public, "partners", .unread, unread: 1, ext: true))
        XCTAssertTrue(ext.contains("external"), ext)
        XCTAssertFalse(ext.contains("private"), ext)
        XCTAssertFalse(FredSlackTabModel.spokenLabel(conv("C1", .public, "general", .channels)).contains("external"))
    }

    // MARK: - The tab view

    private final class Fake {
        var signIns = 0
        var signOutDone: [(SlackResult) -> Void] = []
        var opened: [URL] = []
        /// What the conversation views asked to read; each keeps its completion so a test can answer it.
        var conversationRequests: [(conversation: String, threadTs: String?, before: String?,
                                    done: (SlackConversationOutcome) -> Void)] = []
        var markReads = 0
        var actions: FredSlackActions {
            FredSlackActions(
                signIn: { _, _, _ in self.signIns += 1 },
                signOut: { done in self.signOutDone.append(done) },
                openURL: { self.opened.append($0) },
                conversation: { conversation, thread, before, done in
                    self.conversationRequests.append((conversation, thread, before, done))
                },
                markRead: { _, _, _, _ in self.markReads += 1 })
        }
    }

    /// A clock the tests advance: `schedule` keeps what the tab asked to run later.
    private final class FakeClock {
        var pending: [(seconds: TimeInterval, fire: () -> Void)] = []
        func schedule(_ seconds: TimeInterval, _ fire: @escaping () -> Void) { pending.append((seconds, fire)) }
        func fireAll() { let due = pending; pending = []; due.forEach { $0.fire() } }
    }

    private let fake = Fake()
    private let clock = FakeClock()
    /// The person gate's clock (the arm delay of the sign-out confirmation); tests advance it.
    private var gateNow = ProcessInfo.processInfo.systemUptime
    private var window: NSWindow?
    private var surface: FredSurfaceView?
    private var tabs: [FredSlackTabView] = []

    override func tearDown() {
        for sheetWindow in tabs.compactMap({ $0.window }) {
            if let sheet = sheetWindow.attachedSheet { sheetWindow.endSheet(sheet) }
        }
        tabs = []
        window?.contentView = nil
        window = nil
        surface = nil
        super.tearDown()
    }

    /// A tab not in any window (so a sheet is built but never shown).
    private func makeTab(_ state: SlackState? = nil, source: FredSourceStatus? = nil,
                         voiceOver: Bool = false) -> FredSlackTabView {
        let tab = FredSlackTabView(actions: fake.actions,
                                   gate: PersonGate(voiceOverEnabled: { voiceOver }, allowsSynthetic: { false },
                                                    now: { [unowned self] in gateNow }),
                                   schedule: clock.schedule)
        tab.render(state: state, source: source, in: zone, now: now)
        return tab
    }

    /// A tab in a window, laid out, for reading the list's cells.
    private func makeListedTab(_ state: SlackState?, voiceOver: Bool = false) -> FredSlackTabView {
        let tab = makeTab(state, voiceOver: voiceOver)
        let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 600, height: 420), styleMask: [.titled],
                         backing: .buffered, defer: false)
        w.isReleasedWhenClosed = false
        w.contentView = tab
        tab.frame = NSRect(x: 0, y: 0, width: 600, height: 420)
        tab.layoutSubtreeIfNeeded()
        window?.contentView = nil
        window = w
        tabs.append(tab)
        return tab
    }

    private func find(_ id: String, in root: NSView) -> NSView? {
        if root.accessibilityIdentifier() == id { return root }
        for sub in root.subviews { if let hit = find(id, in: sub) { return hit } }
        return nil
    }

    private func cell(_ tab: FredSlackTabView, _ row: Int) throws -> NSView {
        try XCTUnwrap(tab.table.view(atColumn: 0, row: row, makeIfNecessary: true), "no cell at row \(row)")
    }

    private func label(_ id: String, in cell: NSView) throws -> String {
        let field = try XCTUnwrap(find(id, in: cell) as? NSTextField, "no \(id) in the cell")
        return field.stringValue
    }

    private func visibleButtons(in root: NSView) -> [NSButton] {
        var out: [NSButton] = []
        func walk(_ v: NSView) {
            if let b = v as? NSButton, !b.isHiddenOrHasHiddenAncestor { out.append(b) }
            v.subviews.forEach(walk)
        }
        walk(root)
        return out
    }

    func testBeforeAnyFrameTheTabSaysSlackIsNotSetUpWithNothingToPress() {
        let tab = FredSlackTabView(actions: fake.actions)
        XCTAssertEqual(tab.statusText, "Slack isn't set up on this Mac")
        XCTAssertNil(tab.actionTitle)
        XCTAssertEqual(tab.menuTitles, [])
        XCTAssertFalse(tab.showsList)
        XCTAssertNil(tab.conversationView)
        XCTAssertNil(tab.threadView)
        XCTAssertNil(tab.selectedConversationId)
        XCTAssertNil(tab.connectSheet)
    }

    func testSignedInTheTabShowsTheWordsTheWorkspaceTheMenuAndTheThreeSectionList() throws {
        let tab = makeListedTab(try slackState("slack-state.json"))

        XCTAssertEqual(tab.statusText, "Checked 8:59 am")
        XCTAssertEqual(tab.workspaceText, "Sample Workspace · Signed in as you")
        XCTAssertNil(tab.actionTitle)
        XCTAssertEqual(tab.menuTitles, ["Sign out of Slack…"])
        XCTAssertTrue(tab.showsList)
        XCTAssertEqual(tab.table.numberOfRows, 8)
        XCTAssertEqual(try label("fred.slack.section", in: try cell(tab, 0)), "Direct messages")
        XCTAssertEqual(try label("fred.slack.row.name", in: try cell(tab, 1)), "Pat, Olive, Sam")
        XCTAssertEqual(try label("fred.slack.row.name", in: try cell(tab, 2)), "Pat Peer")
        XCTAssertEqual(try label("fred.slack.section", in: try cell(tab, 3)), "Unread channels")
        XCTAssertEqual(try label("fred.slack.row.name", in: try cell(tab, 4)), "#partners")
        XCTAssertEqual(try label("fred.slack.row.name", in: try cell(tab, 5)), "#oncall-private")
        XCTAssertEqual(try label("fred.slack.section", in: try cell(tab, 6)), "Channels")
        XCTAssertEqual(try label("fred.slack.row.name", in: try cell(tab, 7)), "#general")
    }

    func testARowShowsItsBadgesAndSpeaksItsLabel() throws {
        let tab = makeListedTab(try slackState("slack-state.json"))
        let partners = try cell(tab, 4)   // #partners: external, 1 unread, 1 mention
        XCTAssertEqual(try label("fred.slack.row.mentions", in: partners), "@1")
        XCTAssertEqual(try label("fred.slack.row.unread", in: partners), "1")
        XCTAssertFalse(try XCTUnwrap(find("fred.slack.row.external", in: partners)).isHidden)
        let spoken = partners.accessibilityLabel() ?? ""
        XCTAssertTrue(spoken.contains("#partners") && spoken.contains("external") && spoken.contains("1 unread")
                      && spoken.contains("1 mention"), spoken)

        let general = try cell(tab, 7)   // quiet
        XCTAssertTrue(try XCTUnwrap(find("fred.slack.row.mentions", in: general)).isHidden)
        XCTAssertTrue(try XCTUnwrap(find("fred.slack.row.unread", in: general)).isHidden)
        XCTAssertTrue(try XCTUnwrap(find("fred.slack.row.external", in: general)).isHidden)
        XCTAssertEqual(general.accessibilityLabel(), "#general")
    }

    func testAPrivateChannelShowsALock() throws {
        let tab = makeListedTab(try slackState("slack-state.json"))
        XCTAssertFalse(try XCTUnwrap(find("fred.slack.row.lock", in: try cell(tab, 5))).isHidden)
        XCTAssertTrue(try XCTUnwrap(find("fred.slack.row.lock", in: try cell(tab, 7))).isHidden)
    }

    func testMarkReadNoteShowsWhenMarkReadIsUnavailable() {
        let state = SlackState(status: status(.checked), workspace: workspace, me: me, markReadAvailable: false,
                               conversations: [conv("C1", .public, "one", .channels)])
        let tab = makeTab(state)
        let note = find("fred.slack.markread-note", in: tab) as? NSTextField
        XCTAssertEqual(note?.stringValue, "Slack's mark-as-read needs another permission for the Nostromo Fred app")
        XCTAssertEqual(note?.isHidden, false)
    }

    func testSignedOutShowsSignInAndNoMenuAndNoList() throws {
        let tab = makeTab(try slackState("slack-state-signed-out-ended.json"))
        XCTAssertEqual(tab.statusText, "Slack sign-in ended")
        XCTAssertEqual(tab.actionTitle, "Sign in…")
        XCTAssertEqual(tab.menuTitles, [])
        XCTAssertFalse(tab.showsList)
        XCTAssertEqual(tab.workspaceText, "")
    }

    func testNotConnectedOffersConnectSlack() {
        let tab = makeTab(SlackState(status: status(.notSetUp)))
        XCTAssertEqual(tab.statusText, "Slack isn't connected")
        XCTAssertEqual(tab.actionTitle, "Connect Slack…")
        XCTAssertEqual(tab.menuTitles, [])
    }

    func testElsewhereNamesTheHostWithNoListNoActionAndNoMenu() throws {
        let tab = makeTab(try slackState("slack-state-elsewhere.json"))
        XCTAssertEqual(tab.statusText, "Slack is on kobe")
        XCTAssertNil(tab.actionTitle)
        XCTAssertEqual(tab.menuTitles, [])
        XCTAssertFalse(tab.showsList)
    }

    func testASignedOutStateAfterASignedInOneEmptiesTheListAtOnce() throws {
        let tab = makeListedTab(try slackState("slack-state.json"))
        XCTAssertTrue(tab.showsList)

        tab.render(state: try slackState("slack-state-signed-out-ended.json"), source: nil, in: zone, now: now)

        XCTAssertFalse(tab.showsList)
        XCTAssertEqual(tab.table.numberOfRows, 0)
        XCTAssertEqual(tab.menuTitles, [])
        XCTAssertEqual(tab.workspaceText, "")
    }

    func testEvenAStateFrameThatStillCarriesConversationsShowsNoListOnceSignedOut() {
        let tab = makeListedTab(SlackState(status: status(.signedOut, .signInEnded), workspace: workspace, me: me,
                                           conversations: [conv("C1", .public, "one", .channels)]))
        XCTAssertFalse(tab.showsList)
        XCTAssertEqual(tab.table.numberOfRows, 0)
    }

    // MARK: Selecting

    func testSelectingAConversationSelectsItsRowAndOpensItsConversationView() throws {
        let tab = makeListedTab(try slackState("slack-state.json"))
        XCTAssertNil(tab.conversationView)

        tab.select(conversationId: "D0PAT")

        XCTAssertEqual(tab.selectedConversationId, "D0PAT")
        XCTAssertEqual(tab.table.selectedRow, 2)
        let view = try XCTUnwrap(tab.conversationView, "no conversation view for the chosen conversation")
        XCTAssertEqual(view.context.conversationId, "D0PAT")
        XCTAssertEqual(view.context.title, "Pat Peer")
        XCTAssertNil(view.context.threadTs)
        XCTAssertNil(tab.threadView)
        XCTAssertNotNil(view.superview, "the view is on screen in the tab")
    }

    func testOpeningAConversationAsksToReadItsNewestMessagesAndNothingElse() throws {
        let tab = makeListedTab(try slackState("slack-state.json"))

        tab.select(conversationId: "D0PAT")

        XCTAssertEqual(fake.conversationRequests.count, 1)
        XCTAssertEqual(fake.conversationRequests.first?.conversation, "D0PAT")
        XCTAssertNil(fake.conversationRequests.first?.threadTs)
        XCTAssertNil(fake.conversationRequests.first?.before, "the newest page")
        XCTAssertEqual(fake.markReads, 0, "opening a conversation marks nothing read")
    }

    func testSelectingTheSameConversationAgainKeepsItsViewAndAsksAgainForNothing() throws {
        let tab = makeListedTab(try slackState("slack-state.json"))
        tab.select(conversationId: "D0PAT")
        let first = tab.conversationView

        tab.select(conversationId: "D0PAT")

        XCTAssertTrue(tab.conversationView === first)
        XCTAssertEqual(fake.conversationRequests.count, 1)
    }

    func testChoosingAnotherConversationReplacesTheViewAndDropsTheFirstOnesMessages() throws {
        let tab = makeListedTab(try slackState("slack-state.json"))
        tab.select(conversationId: "C0GENERAL")
        let general = try XCTUnwrap(tab.conversationView)
        let raw = try fixtureObject("slack-conversation.json", index: 0)
        let frame = try XCTUnwrap(slackConversation(raw))
        fake.conversationRequests[0].done(.frame(frame))
        XCTAssertFalse(general.messageViews.isEmpty)

        tab.select(conversationId: "D0PAT")

        XCTAssertEqual(tab.conversationView?.context.conversationId, "D0PAT")
        XCTAssertFalse(tab.conversationView === general)
        XCTAssertTrue(general.messageViews.isEmpty, "the first conversation's messages were kept")
        XCTAssertNil(general.superview)
    }

    func testAConversationNotInTheListStillGetsAViewAndTheSelectionIsRemembered() throws {
        let tab = makeListedTab(try slackState("slack-state.json"))
        tab.select(conversationId: "C0GONE")
        XCTAssertEqual(tab.selectedConversationId, "C0GONE")
        XCTAssertEqual(tab.table.selectedRow, -1, "no row to select for it")
        XCTAssertEqual(tab.conversationView?.context.conversationId, "C0GONE")
    }

    func testSelectingWhileNotSignedInOpensNothing() throws {
        let tab = makeListedTab(try slackState("slack-state-signed-out-ended.json"))
        tab.select(conversationId: "D0PAT")
        XCTAssertNil(tab.selectedConversationId)
        XCTAssertNil(tab.conversationView)
        XCTAssertTrue(fake.conversationRequests.isEmpty)
    }

    func testAnUnconfiguredTabOpensNoConversationView() throws {
        let tab = FredSlackTabView(actions: nil)
        tab.render(state: try slackState("slack-state.json"), source: nil, in: zone, now: now)
        tab.select(conversationId: "D0PAT")
        XCTAssertEqual(tab.selectedConversationId, "D0PAT")
        XCTAssertNil(tab.conversationView, "nothing to read with")
    }

    func testTheConversationViewKeepsItsHeaderCurrentWhenANewStateArrives() throws {
        let tab = makeListedTab(try slackState("slack-state.json"))
        tab.select(conversationId: "D0PAT")
        let view = try XCTUnwrap(tab.conversationView)
        XCTAssertTrue(view.context.markReadAvailable)

        tab.render(state: SlackState(status: status(.checked), workspace: workspace, me: me, markReadAvailable: false,
                                     conversations: [conv("D0PAT", .im, "Pat Peer", .dms)]),
                   source: nil, in: zone, now: now)

        XCTAssertTrue(tab.conversationView === view, "a new state does not close the open conversation")
        XCTAssertFalse(view.context.markReadAvailable)
        XCTAssertTrue(view.markReadIsVisible, "Mark read in Fred stays on a read-only app")
        XCTAssertEqual(view.markReadButtonTitle, "Mark read in Fred")
    }

    func testClickingARowSelectsThatConversationButClickingASectionHeaderDoesNot() throws {
        let tab = makeListedTab(try slackState("slack-state.json"))

        tab.table.selectRowIndexes(IndexSet(integer: 0), byExtendingSelection: false)   // a header
        XCTAssertNil(tab.selectedConversationId)
        XCTAssertNil(tab.conversationView, "a section header opens nothing")

        tab.table.selectRowIndexes(IndexSet(integer: 7), byExtendingSelection: false)   // #general
        XCTAssertEqual(tab.selectedConversationId, "C0GENERAL")
        XCTAssertEqual(tab.conversationView?.context.conversationId, "C0GENERAL")
        XCTAssertEqual(fake.conversationRequests.map { $0.conversation }, ["C0GENERAL"])
    }

    // MARK: The button

    func testConnectAndSignInOpenTheConnectSheet() throws {
        let connect = makeListedTab(SlackState(status: status(.notSetUp)))
        XCTAssertNil(connect.connectSheet)
        connect.actionPressed()
        XCTAssertNotNil(connect.connectSheet)

        let signIn = makeListedTab(try slackState("slack-state-signed-out-ended.json"))
        signIn.actionPressed()
        XCTAssertNotNil(signIn.connectSheet)

        let appToken = makeListedTab(SlackState(status: status(.liveOff, .appTokenInvalid), workspace: workspace, me: me))
        XCTAssertEqual(appToken.actionTitle, "Sign in…")
        appToken.actionPressed()
        XCTAssertNotNil(appToken.connectSheet)
    }

    func testRetryAndTryAgainAskTheDaemonToCheckAgainAndOpenNoSheet() {
        let states = [
            SlackState(status: status(.liveOff, .socketModeOff), workspace: workspace, me: me),
            SlackState(status: status(.stale), workspace: workspace, me: me),
            SlackState(status: status(.signedOut, .keychainDenied)),
        ]
        for state in states {
            let tab = makeTab(state)
            var retries = 0
            tab.onRetry = { retries += 1 }
            XCTAssertNotNil(tab.actionTitle)
            tab.actionPressed()
            XCTAssertEqual(retries, 1, "\(state.status.state)")
            XCTAssertNil(tab.connectSheet, "\(state.status.state)")
        }
    }

    func testPressingWhenThereIsNoButtonDoesNothing() throws {
        let tab = makeTab(try slackState("slack-state-elsewhere.json"))
        var retries = 0
        tab.onRetry = { retries += 1 }
        tab.actionPressed()
        XCTAssertEqual(retries, 0)
        XCTAssertNil(tab.connectSheet)
    }

    func testAConnectPressWithNoWindowBuildsNoSheetSoTheNextPressCanOpenOne() {
        let tab = makeTab(SlackState(status: status(.notSetUp)))
        tab.actionPressed()
        XCTAssertNil(tab.connectSheet)

        let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 600, height: 420), styleMask: [.titled],
                         backing: .buffered, defer: false)
        w.isReleasedWhenClosed = false
        w.contentView = tab
        window = w
        tabs.append(tab)
        tab.actionPressed()
        XCTAssertNotNil(tab.connectSheet, "nothing left behind to block the next press")
    }

    func testAnUnconfiguredTabWithNoActionsOpensNoSheet() {
        let tab = FredSlackTabView(actions: nil)
        tab.render(state: SlackState(status: status(.notSetUp)), source: nil, in: zone, now: now)
        tab.actionPressed()
        XCTAssertNil(tab.connectSheet)
    }

    // MARK: Signing out

    private let revokeNote = "Also revoke the app-level token in your Slack app's settings (Basic Information → App-Level Tokens)."

    func testSigningOutAsksFirstAndOnConfirmSendsItAndThenSaysToRevokeTheAppToken() throws {
        let tab = makeTab(try slackState("slack-state.json"))
        var asked = 0
        tab.confirmSignOut = { decide in asked += 1; decide(true) }

        tab.signOutChosen()

        XCTAssertEqual(asked, 1)
        XCTAssertEqual(fake.signOutDone.count, 1)
        XCTAssertNil(tab.infoText, "nothing to say until the daemon answers")

        fake.signOutDone[0](SlackResult(requestId: "r", op: .signOut, ok: true))

        XCTAssertEqual(tab.infoText, revokeNote)
        let info = find("fred.slack.info", in: tab) as? NSTextField
        XCTAssertEqual(info?.stringValue, revokeNote)
        XCTAssertEqual(info?.isHidden, false)
    }

    func testASecondSignOutWhileOneIsOutSendsNothing() throws {
        let tab = makeTab(try slackState("slack-state.json"))
        tab.confirmSignOut = { decide in decide(true) }

        tab.signOutChosen()
        tab.signOutChosen()

        XCTAssertEqual(fake.signOutDone.count, 1, "a second click sent a second slack_sign_out")
        fake.signOutDone[0](SlackResult(requestId: "r", op: .signOut, ok: false, reason: .keychainUnavailable))
        tab.signOutChosen()
        XCTAssertEqual(fake.signOutDone.count, 2, "after the answer, signing out can be tried again")
    }

    func testTheDefaultConfirmationSignsOutOnlyForAPerson() throws {
        let tab = makeListedTab(try slackState("slack-state.json"))
        tab.signOutChosen()
        let confirmation = try XCTUnwrap(tab.signOutConfirmation, "the default asks first")

        _ = confirmation.confirmButton.accessibilityPerformPress()   // VoiceOver is off

        XCTAssertTrue(fake.signOutDone.isEmpty, "no person gate on Sign out: an Accessibility press signed out")
        XCTAssertNotNil(tab.signOutConfirmation, "the question stays up")

        confirmation.cancelPressed()
        XCTAssertNil(tab.signOutConfirmation)
        XCTAssertTrue(fake.signOutDone.isEmpty)
    }

    func testTheDefaultConfirmationSignsOutForAnAccessibilityPressWithVoiceOverOn() throws {
        let tab = makeListedTab(try slackState("slack-state.json"), voiceOver: true)
        tab.signOutChosen()
        let confirmation = try XCTUnwrap(tab.signOutConfirmation)
        gateNow += PersonGate.armDelay + 0.1

        _ = confirmation.confirmButton.accessibilityPerformPress()

        XCTAssertEqual(fake.signOutDone.count, 1)
        XCTAssertNil(tab.signOutConfirmation)
    }

    func testThePromptDoesNotConfirmBeforeItsArmDelay() throws {
        let tab = makeListedTab(try slackState("slack-state.json"), voiceOver: true)
        tab.signOutChosen()
        let confirmation = try XCTUnwrap(tab.signOutConfirmation)
        gateNow += PersonGate.armDelay - 0.1

        _ = confirmation.confirmButton.accessibilityPerformPress()

        XCTAssertTrue(fake.signOutDone.isEmpty, "a press the moment the prompt opened signed out")
        XCTAssertNotNil(tab.signOutConfirmation)
    }

    func testWithNoAnswerInTimeTheTabSaysItCouldNotTellAndSignOutIsOfferedAgain() throws {
        let tab = makeTab(try slackState("slack-state.json"))
        tab.confirmSignOut = { decide in decide(true) }

        tab.signOutChosen()
        XCTAssertEqual(clock.pending.map { $0.seconds }, [FredSlackTabModel.signOutTimeout])
        tab.signOutChosen()
        XCTAssertEqual(fake.signOutDone.count, 1, "still waiting: no second request")

        clock.fireAll()

        XCTAssertEqual(tab.infoText, FredSlackTabModel.signOutUnknownWords)
        let info = find("fred.slack.info", in: tab) as? NSTextField
        XCTAssertEqual(info?.stringValue, FredSlackTabModel.signOutUnknownWords)
        XCTAssertEqual(info?.isHidden, false)

        // A late answer changes nothing; Sign out works again.
        fake.signOutDone[0](SlackResult(requestId: "r", op: .signOut, ok: true))
        XCTAssertEqual(tab.infoText, FredSlackTabModel.signOutUnknownWords)
        tab.signOutChosen()
        XCTAssertEqual(fake.signOutDone.count, 2)
    }

    func testAnAnswerBeforeTheSignOutTimeoutMakesTheTimeoutDoNothing() throws {
        let tab = makeTab(try slackState("slack-state.json"))
        tab.confirmSignOut = { decide in decide(true) }
        tab.signOutChosen()
        fake.signOutDone[0](SlackResult(requestId: "r", op: .signOut, ok: true))

        clock.fireAll()

        XCTAssertEqual(tab.infoText, revokeNote)
    }

    func testTheWorkspaceNameIsCleanedLikeEveryOtherName() {
        let hostile = SlackWorkspace(name: "Ac\u{202E}me\u{200B}\nCo\u{7}", domain: "acme", teamId: "T0")
        let m = model(SlackState(status: status(.live), workspace: hostile, me: me))
        let line = m.workspaceLine ?? ""
        for scalar in ["\u{202E}", "\u{200B}", "\n", "\u{7}"] { XCTAssertFalse(line.contains(scalar)) }
        XCTAssertTrue(line.hasSuffix(" · Signed in as you"))
        XCTAssertTrue(line.hasPrefix("Ac"))
    }

    func testDecliningTheConfirmationSignsNothingOut() throws {
        let tab = makeTab(try slackState("slack-state.json"))
        tab.confirmSignOut = { decide in decide(false) }

        tab.signOutChosen()

        XCTAssertTrue(fake.signOutDone.isEmpty)
        XCTAssertNil(tab.infoText)
    }

    func testARefusedSignOutSaysSoAndDoesNotSayToRevoke() throws {
        let tab = makeTab(try slackState("slack-state.json"))
        tab.confirmSignOut = { decide in decide(true) }
        tab.signOutChosen()

        fake.signOutDone[0](SlackResult(requestId: "r", op: .signOut, ok: false, reason: .keychainUnavailable))

        XCTAssertEqual(tab.infoText, "Couldn't sign out of Slack.")
    }

    func testTheRevokeNoteSurvivesTheSignedOutStateThatFollowsAndGoesWhenSignedInAgain() throws {
        let tab = makeTab(try slackState("slack-state.json"))
        tab.confirmSignOut = { decide in decide(true) }
        tab.signOutChosen()
        fake.signOutDone[0](SlackResult(requestId: "r", op: .signOut, ok: true))

        tab.render(state: try slackState("slack-state-signed-out-ended.json"), source: nil, in: zone, now: now)
        XCTAssertEqual(tab.infoText, revokeNote, "the sign-out's own signed_out frame must not erase it")

        tab.render(state: try slackState("slack-state.json"), source: nil, in: zone, now: now)
        XCTAssertNil(tab.infoText, "a signed-in state ends the note")
    }

    // MARK: Nothing that writes

    func testTheTabOffersNoWayToPostReactEditDeleteUploadSearchJoinOrLeave() throws {
        let forbidden = try NSRegularExpression(pattern: "post|react|edit|delete|upload|search|join|leave|reply|send",
                                                options: [.caseInsensitive])
        for state in [try slackState("slack-state.json"), try slackState("slack-state-signed-out-ended.json"),
                      try slackState("slack-state-elsewhere.json"), SlackState(status: status(.notSetUp))] {
            let tab = makeListedTab(state)
            var words = visibleButtons(in: tab).map(\.title)
            for button in visibleButtons(in: tab).compactMap({ $0 as? NSPopUpButton }) {
                words += button.itemTitles
            }
            for word in words {
                let range = NSRange(word.startIndex..., in: word)
                XCTAssertNil(forbidden.firstMatch(in: word, range: range), "'\(word)' offers a write")
            }
        }
    }

    func testSignedInTheOnlyControlBesidesTheListIsTheMenuWithSignOutAndSignedOutOnlyTheActionButton() throws {
        let signedIn = makeListedTab(try slackState("slack-state.json"))
        let others = visibleButtons(in: signedIn).filter { !($0 is NSPopUpButton) }.map(\.title)
        XCTAssertEqual(others, [])
        XCTAssertEqual(signedIn.menuTitles, ["Sign out of Slack…"])

        let signedOut = makeListedTab(try slackState("slack-state-signed-out-ended.json"))
        XCTAssertEqual(visibleButtons(in: signedOut).map(\.title), ["Sign in…"])
    }

    // MARK: - Needs you integration

    private func noopScheduler() -> FredScheduler {
        FredScheduler(every: { _, _ in AnyCancellable {} }, after: { _, _ in AnyCancellable {} })
    }

    private func detailActions() -> FredDetailActions {
        FredDetailActions(
            requestDetail: { id, done in done(.failure(WorkError(code: "not_found", message: "no detail for \(id)"))) },
            seedFred: { _, done in done(nil) },
            open: { _ in },
            join: { _ in })
    }

    @discardableResult
    private func makeSurface(slack: SlackState?, file: String = "fred-state-needs-you-slack.json") throws -> FredSurfaceView {
        guard case .fredState(let mailbox, let calendar, let needsYou, let sources, _) = try frame(file) else {
            throw XCTSkip("\(file) is not a fred_state")
        }
        let model = FredSurfaceModel(mailbox: mailbox, calendar: calendar, isConnected: true, needsYou: needsYou,
                                     sources: sources ?? [], slackState: slack)
        let view = FredSurfaceView(model: model, clock: { Self.t0 }, pasteboard: NSPasteboard(name: NSPasteboard.Name("fred-slack-test-\(UUID().uuidString)")),
                                   timeZone: zone, scheduler: noopScheduler(), detail: detailActions(),
                                   slack: fake.actions)
        let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 420), styleMask: [.titled],
                         backing: .buffered, defer: false)
        w.isReleasedWhenClosed = false
        w.contentView = view
        view.layoutSubtreeIfNeeded()
        window = w
        surface = view
        return view
    }

    private func needsCell(_ view: FredSurfaceView, _ row: Int) throws -> NSView {
        let table = try XCTUnwrap(find("fred.needs.table", in: view) as? NSTableView)
        return try XCTUnwrap(table.view(atColumn: 0, row: row, makeIfNecessary: true), "no Needs you cell \(row)")
    }

    private func needsTitle(_ view: FredSurfaceView, _ row: Int) throws -> String {
        try label("fred.needs.row.title", in: try needsCell(view, row))
    }

    private func row(_ id: String, _ kind: NeedsYouKind, title: String, from: String? = nil) -> NeedsYouRow {
        NeedsYouRow(id: id, source: .slack, kind: kind, title: title, from: from)
    }

    func testSlackRowsInNeedsYouShowTheSlackGlyphAndTheWordSlack() throws {
        let view = try makeSurface(slack: try slackState("slack-state.json"))

        XCTAssertEqual(FredNeedsYouPresentation.glyphName(.slack), "number")
        for index in 2...4 {
            let cell = try needsCell(view, index)
            let glyph = try XCTUnwrap(find("fred.needs.row.glyph", in: cell) as? NSImageView)
            XCTAssertEqual(glyph.image?.accessibilityDescription, "Slack", "row \(index)")
            XCTAssertEqual(try label("fred.needs.row.from", in: cell), "Slack", "row \(index)")
            XCTAssertTrue((cell.accessibilityLabel() ?? "").contains("Slack"), "row \(index)")
        }
    }

    func testSlackRowsReadAsTheyDoInNeedsYou() throws {
        let view = try makeSurface(slack: try slackState("slack-state.json"))

        XCTAssertEqual(try needsTitle(view, 2), "Olive Other in #general: hey @Sam Sample, can you look at this?")
        XCTAssertEqual(try needsTitle(view, 3), "Pat Peer: Quick question about the release")
        XCTAssertEqual(try needsTitle(view, 4), "Reply in thread: Anyone free to review?")
    }

    func testAMentionNamesNoChannelWhenSlackStateDoesNotHaveIt() throws {
        let view = try makeSurface(slack: nil)
        XCTAssertEqual(try needsTitle(view, 2), "Olive Other: hey @Sam Sample, can you look at this?")
    }

    func testTheSlackTitleRulesWithAndWithoutTheConversation() {
        let general = [conv("C0GENERAL", .public, "general", .channels)]
        let mention = row("slack:C0GENERAL:1796914740.000100", .slackMention, title: "hey @Sam Sample, can you look at this?",
                          from: "Olive Other")
        XCTAssertEqual(FredNeedsYouPresentation.slackTitle(mention, conversations: general),
                       "Olive Other in #general: hey @Sam Sample, can you look at this?")
        XCTAssertEqual(FredNeedsYouPresentation.slackTitle(mention, conversations: []),
                       "Olive Other: hey @Sam Sample, can you look at this?")
        XCTAssertEqual(FredNeedsYouPresentation.slackTitle(mention, conversations: [conv("C0OTHER", .public, "other", .channels)]),
                       "Olive Other: hey @Sam Sample, can you look at this?")
        let dm = row("slack:D0PAT", .slackDm, title: "Quick question about the release", from: "Pat Peer")
        XCTAssertEqual(FredNeedsYouPresentation.slackTitle(dm, conversations: []),
                       "Pat Peer: Quick question about the release")
        let thread = row("slack:C0GENERAL:1796914500.000100:thread", .slackThread, title: "Anyone free to review?",
                         from: "Olive Other")
        XCTAssertEqual(FredNeedsYouPresentation.slackTitle(thread, conversations: general),
                       "Reply in thread: Anyone free to review?")
    }

    // MARK: Hostile text

    private let hostileName = "Pat\u{202E}evil\u{7}\u{1B}[31m\u{200B}Peer"

    private func assertClean(_ text: String, _ what: String, file: StaticString = #filePath, line: UInt = #line) {
        for scalar in text.unicodeScalars {
            XCTAssertFalse(AgentDisplayText.isInvisible(scalar) || CharacterSet.controlCharacters.contains(scalar),
                           "\(what) holds U+\(String(scalar.value, radix: 16)): \(text.debugDescription)",
                           file: file, line: line)
        }
    }

    func testAHostileConversationNameIsCleanedInTheModelTheRowAndItsSpokenLabel() throws {
        let hostile = conv("D0EVIL", .im, hostileName, .dms, unread: 1)
        XCTAssertEqual(FredSlackTabModel.displayName(hostile), "Patevil [31mPeer")
        assertClean(FredSlackTabModel.displayName(hostile), "display name")
        assertClean(FredSlackTabModel.spokenLabel(hostile), "spoken label")

        let tab = makeListedTab(SlackState(status: status(.live), workspace: workspace, me: me, conversations: [hostile]))
        let cell = try cell(tab, 1)
        assertClean(try label("fred.slack.row.name", in: cell), "row name")
        assertClean(cell.accessibilityLabel() ?? "", "row accessibility label")
    }

    func testAnEmojiNameSurvivesCleaning() {
        let name = "Team 🚀 Launch 🎉"
        XCTAssertEqual(FredSlackTabModel.displayName(conv("C1", .public, name, .channels)), "#\(name)")
    }

    func testAZeroWidthJoinerIsStrippedSoAJoinedEmojiBecomesItsParts() {
        // The cleaning drops format characters on purpose (U+200D hides text), so a joined emoji splits.
        let joined = "Team 👩\u{200D}💻"
        XCTAssertEqual(FredSlackTabModel.displayName(conv("C1", .public, joined, .channels)), "#Team 👩💻")
    }

    func testAVeryLongNameIsCutAtTheLimitWithAnEllipsis() {
        let shown = FredSlackTabModel.displayName(conv("D1", .im, String(repeating: "N", count: 5_000), .dms))
        XCTAssertEqual(shown.count, FredSlackText.nameLimit)
        XCTAssertTrue(shown.hasSuffix("…"))
    }

    func testANameThatIsOnlyHiddenCharactersGetsAPlainFallback() {
        XCTAssertEqual(FredSlackTabModel.displayName(conv("D1", .im, "\u{202E}\u{200B}", .dms)), "Direct message")
        XCTAssertEqual(FredSlackTabModel.displayName(conv("C1", .public, "\u{7}", .channels)), "Channel")
    }

    func testHostileSenderTitleAndChannelAreCleanedInSlackNeedsYouRows() {
        let channel = conv("C0GENERAL", .public, "gen\u{202E}eral\u{7}", .channels)
        let mention = row("slack:C0GENERAL:1796914740.000100", .slackMention,
                          title: "look\u{202E}\u{7}\nat \(String(repeating: "t", count: 2_000)) 🙂", from: hostileName)
        let line = FredNeedsYouPresentation.slackTitle(mention, conversations: [channel])
        assertClean(line, "needs-you line")
        XCTAssertTrue(line.hasPrefix("Patevil [31mPeer in #general: look at ttt"), line)
        XCTAssertLessThanOrEqual(line.count, FredSlackText.nameLimit * 2 + FredSlackText.titleLimit + 12)

        let dm = row("slack:D0EVIL", .slackDm, title: "hi\u{202E}", from: hostileName)
        assertClean(FredNeedsYouPresentation.slackTitle(dm, conversations: []), "dm line")
        let thread = row("slack:C0:1.0:thread", .slackThread, title: "t\u{202E}x", from: nil)
        assertClean(FredNeedsYouPresentation.slackTitle(thread, conversations: []), "thread line")
        let spoken = FredNeedsYouPresentation.spokenLabel(mention, now: now, zone: zone, slackConversations: [channel])
        assertClean(spoken, "spoken label")
    }

    func testTheConversationIdIsPulledOutOfASlackRowsId() {
        XCTAssertEqual(FredNeedsYouPresentation.slackConversationId(row("slack:D0PAT", .slackDm, title: "x")), "D0PAT")
        XCTAssertEqual(FredNeedsYouPresentation.slackConversationId(
            row("slack:C0GENERAL:1796914740.000100", .slackMention, title: "x")), "C0GENERAL")
        XCTAssertEqual(FredNeedsYouPresentation.slackConversationId(
            row("slack:C0GENERAL:1796914740.000100:thread", .slackThread, title: "x")), "C0GENERAL")
        let mail = NeedsYouRow(id: "mail:m1", source: .mail, kind: .unreadMail, title: "x")
        XCTAssertNil(FredNeedsYouPresentation.slackConversationId(mail))
    }

    func testOpeningASlackRowSwitchesToTheSlackTabWithThatConversationSelected() throws {
        let view = try makeSurface(slack: try slackState("slack-state.json"))
        XCTAssertEqual(view.selectedTab, .needsYou)

        view.selectNeedsYouRow(3)   // the DM with Pat Peer
        view.layoutSubtreeIfNeeded()

        XCTAssertEqual(view.selectedTab, .slack)
        XCTAssertEqual(view.slackTabView.selectedConversationId, "D0PAT")
        XCTAssertEqual(view.slackTabView.table.selectedRow, 2)
        XCTAssertFalse(view.slackTabView.isHiddenOrHasHiddenAncestor)
        XCTAssertFalse(view.subviews.contains { $0 is FredDetailView }, "a Slack row opens no detail view")
    }

    func testOpeningASlackThreadRowSelectsItsChannel() throws {
        let view = try makeSurface(slack: try slackState("slack-state.json"))

        view.selectNeedsYouRow(4)
        view.layoutSubtreeIfNeeded()

        XCTAssertEqual(view.selectedTab, .slack)
        XCTAssertEqual(view.slackTabView.selectedConversationId, "C0GENERAL")
        XCTAssertEqual(view.slackTabView.table.selectedRow, 7)
    }

    func testTheSlackTabOfTheSurfaceFollowsTheModelsSlackState() throws {
        let view = try makeSurface(slack: try slackState("slack-state.json"))
        view.selectTab(.slack)
        XCTAssertEqual(view.slackTabView.statusText, "Checked 8:59 am")
        XCTAssertTrue(view.slackTabView.showsList)

        var model = view.model
        model.slackState = try slackState("slack-state-signed-out-ended.json")
        view.model = model

        XCTAssertEqual(view.slackTabView.statusText, "Slack sign-in ended")
        XCTAssertFalse(view.slackTabView.showsList)
        XCTAssertEqual(view.slackTabView.actionTitle, "Sign in…")
    }
}

// MARK: - The sign-out confirmation's person gate

/// "Sign out of Slack?": its Sign out button acts only for a person, the same rule as the device approvals
/// switch (see `DevicesSettingsSwitchTests`). Driven the way AppKit and Accessibility drive a real button.
final class FredSlackSignOutGateTests: MouseQueueTestCase {

    private var windows: [NSWindow] = []
    private var decisions: [Bool] = []
    /// The gate's clock; events are stamped from it, and `armed()` moves it past the arm delay.
    private var gateNow = ProcessInfo.processInfo.systemUptime

    private func armed() { gateNow += PersonGate.armDelay + 0.1 }

    private func click(in c: FredSlackSignOutConfirmation, count: Int = 1) {
        let event = GestureFixtures.mouse(.leftMouseUp, in: c.window, timestamp: gateNow, clickCount: count)
        c.confirmButton.whileHandling(event) { c.confirmButton.performClick(nil) }
    }

    override func tearDown() {
        for w in windows { w.contentView = nil; w.close() }
        windows = []
        decisions = []
        super.tearDown()
    }

    private func makeConfirmation(voiceOver: Bool = false) -> FredSlackSignOutConfirmation {
        let gate = PersonGate(voiceOverEnabled: { voiceOver }, allowsSynthetic: { false },
                              now: { [unowned self] in gateNow })
        let c = FredSlackSignOutConfirmation(gate: gate)
        c.onDecision = { [unowned self] in decisions.append($0) }
        c.window.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        c.window.orderFrontRegardless()
        windows.append(c.window)
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))
        return c
    }

    private func makeCurrent(_ event: NSEvent) {
        _ = NSApplication.shared
        NSApp.postEvent(event, atStart: true)
        _ = NSApp.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 1), inMode: .default, dequeue: true)
        XCTAssertEqual(NSApp.currentEvent?.type, event.type, "could not make the event current")
    }

    func testAnAccessibilityPressWithVoiceOverOffDoesNotSignOutEvenRightAfterAPersonsClick() {
        let c = makeConfirmation(voiceOver: false)
        makeCurrent(GestureFixtures.mouse(.leftMouseUp, in: c.window))

        _ = c.confirmButton.accessibilityPerformPress()

        XCTAssertEqual(decisions, [], "no person gate on Sign out: an Accessibility press confirmed it")
    }

    func testAnAccessibilityPressWithVoiceOverOnSignsOut() {
        let c = makeConfirmation(voiceOver: true)
        makeCurrent(GestureFixtures.mouse(.leftMouseUp, in: c.window))
        armed()
        _ = c.confirmButton.accessibilityPerformPress()
        XCTAssertEqual(decisions, [true])
    }

    func testAPersonsClickSignsOut() {
        let c = makeConfirmation()
        armed()
        click(in: c)
        XCTAssertEqual(decisions, [true])
    }

    func testAClickBeforeTheArmDelayDoesNothingAndALaterOneSignsOut() {
        let c = makeConfirmation()
        gateNow += PersonGate.armDelay - 0.1
        click(in: c)
        XCTAssertEqual(decisions, [], "the click that opened the prompt (or a fast second one) signed out")
        armed()
        click(in: c)
        XCTAssertEqual(decisions, [true])
    }

    func testTheSecondClickOfADoubleClickDoesNotSignOut() {
        let c = makeConfirmation()
        armed()
        click(in: c, count: 2)
        XCTAssertEqual(decisions, [])
    }

    func testAProgrammaticClickDoesNotSignOutEvenWhenAFreshClickIsCurrent() {
        let c = makeConfirmation()
        makeCurrent(GestureFixtures.mouse(.leftMouseUp, in: c.window))
        c.confirmButton.performClick(nil)
        XCTAssertEqual(decisions, [], "no person gate on Sign out: a programmatic click confirmed it")
    }

    func testAnAppControlClickDoesNotSignOutEvenWithVoiceOverOn() throws {
        let c = makeConfirmation(voiceOver: true)
        let marked = try GestureFixtures.marked(GestureFixtures.mouse(.leftMouseUp, in: c.window))
        c.confirmButton.whileHandling(marked) { c.confirmButton.performClick(nil) }
        XCTAssertEqual(decisions, [])
    }

    func testCancelDeclinesAndAnAccessibilityPressOnItNeedsNoGate() {
        let c = makeConfirmation()
        _ = c.cancelButton.accessibilityPerformPress()
        XCTAssertEqual(decisions, [false])
    }

    func testTheDecisionIsReportedOnce() {
        let c = makeConfirmation()
        armed()
        click(in: c)
        click(in: c)
        c.cancelPressed()
        XCTAssertEqual(decisions, [true])
    }
}
