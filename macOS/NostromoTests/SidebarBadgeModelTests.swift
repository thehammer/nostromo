import XCTest
import Combine
import NostromoKit

// Behavioural spec for `SidebarBadgeModel`: the per-tag badges the sidebar shows, which
// tags need the operator, where a pill click lands, and the refresh debounce. All times
// are injected; nothing reads the wall clock and nothing is timing-asserted.

final class SidebarBadgeModelTests: XCTestCase {

    // MARK: - Fixtures

    /// 2026-10-10 15:00:00 UTC (10:00 CDT).
    private let now = Date(timeIntervalSince1970: 1_791_644_400)

    private func decode<T: Decodable>(_ type: T.Type, _ json: String) throws -> T {
        let d = JSONDecoder()
        d.dateDecodingStrategy = .iso8601
        return try d.decode(T.self, from: Data(json.utf8))
    }

    private func mailbox(unread: Int, stale: Bool = false) throws -> MailboxSnapshot {
        try decode(MailboxSnapshot.self, "{\"unread_count\": \(unread), \"stale\": \(stale), \"items\": []}")
    }

    private func todos(_ dues: [String?], stale: Bool = false) throws -> TeriTodosSnapshot {
        let items = dues.enumerated().map { i, due -> String in
            let d = due.map { "\"due_date\": \"\($0)\"," } ?? ""
            return "{\"id\": \(i + 1), \(d) \"title\": \"t\(i)\", \"status\": \"open\", \"priority\": 3}"
        }
        return try decode(TeriTodosSnapshot.self, "{\"items\": [\(items.joined(separator: ","))], \"stale\": \(stale)}")
    }

    private func inputs(
        mail: MailboxSnapshot? = nil, teri: TeriTodosSnapshot? = nil, mother: MotherStatus = MotherStatus(),
        perri: Int = 0, perriStale: Bool = false, perriError: String? = nil, perriLoading: Bool = false
    ) -> BadgeInputs {
        BadgeInputs(fredMailbox: mail, fredCalendar: nil, teriTodos: teri, motherStatus: mother,
                    perriQueueCount: perri, perriQueueStale: perriStale,
                    perriQueueError: perriError, perriQueueLoading: perriLoading)
    }

    private func updated(_ i: BadgeInputs, from model: SidebarBadgeModel = SidebarBadgeModel()) -> SidebarBadgeModel {
        var m = model
        m.update(i, now: now)
        return m
    }

    private func isCount(_ pill: String?) -> Bool {
        pill?.rangeOfCharacter(from: .decimalDigits) != nil
    }

    // MARK: - Publishing per tag

    func testUpdatePublishesEachBuiltInRowsBadgeUnderItsOwnTag() throws {
        let m = updated(inputs(mail: try mailbox(unread: 12),
                               teri: try todos(["2026-10-10", nil]),
                               mother: MotherStatus(running: 2, queued: 1),
                               perri: 4))
        XCTAssertEqual(m.badge(for: "fred")?.pill, "12")
        XCTAssertEqual(m.badge(for: "teri")?.pill, "2")
        XCTAssertEqual(m.badge(for: "mother")?.pill, "3")
        XCTAssertEqual(m.badge(for: "perri")?.pill, "4")
    }

    func testBadgeIsNilForTagsWithNothingToShowAndForUnknownTags() {
        let m = updated(inputs())
        for tag in ["fred", "teri", "mother", "perri", "no-such-tag"] {
            XCTAssertNil(m.badge(for: tag), tag)
        }
    }

    func testAFreshModelHasNoBadgesAndNoAttention() {
        let m = SidebarBadgeModel()
        XCTAssertNil(m.badge(for: "fred"))
        XCTAssertTrue(m.attentionTags.isEmpty)
    }

    func testUpdateReplacesThePreviousBadgesAndClearsWhatNoLongerApplies() throws {
        var m = updated(inputs(mail: try mailbox(unread: 12), perri: 4))
        m.update(inputs(), now: now)
        XCTAssertNil(m.badge(for: "fred"))
        XCTAssertNil(m.badge(for: "perri"))
    }

    // MARK: - Attention

    func testOverdueTodosPutTeriInTheAttentionTags() throws {
        let m = updated(inputs(teri: try todos(["2026-10-09"])))
        XCTAssertEqual(m.attentionTags, ["teri"])
    }

    func testADisabledAgentPublishesNoBadgeAndRaisesNoAttention() throws {
        var m = SidebarBadgeModel()
        m.update(inputs(teri: try todos(["2026-10-09"])), now: now, enabled: EnabledAgents(disabled: ["teri"]))
        XCTAssertNil(m.badge(for: "teri"))
        XCTAssertFalse(m.attentionTags.contains("teri"))
    }

    func testCombinedAttentionTagsKeepStoreTagsAndAddBadgeTags() throws {
        let m = updated(inputs(teri: try todos(["2026-10-09"])))
        XCTAssertEqual(m.combinedAttentionTags(storeTags: ["fred"]), ["fred", "teri"])
    }

    func testCombinedAttentionTagsWithNoBadgeAttentionAreExactlyTheStoreTags() throws {
        let m = updated(inputs(teri: try todos(["2026-10-20"])))
        XCTAssertEqual(m.combinedAttentionTags(storeTags: ["fred", "perri"]), ["fred", "perri"])
        XCTAssertEqual(SidebarBadgeModel().combinedAttentionTags(storeTags: ["x"]), ["x"])
    }

    func testMotherAwaitingNeedsAttention() {
        let m = updated(inputs(mother: MotherStatus(awaiting: 1)))
        XCTAssertTrue(m.attentionTags.contains("mother"))
    }

    // MARK: - Fresh then stale

    func testTeriGoingStaleDropsItsPillAndItsOverdueAttention() throws {
        var m = updated(inputs(teri: try todos(["2026-10-09"])))
        XCTAssertEqual(m.badge(for: "teri")?.pill, "1")
        XCTAssertTrue(m.attentionTags.contains("teri"))

        m.update(inputs(teri: try todos(["2026-10-09"], stale: true)), now: now)
        XCTAssertFalse(isCount(m.badge(for: "teri")?.pill))
        XCTAssertFalse(m.attentionTags.contains("teri"))
        XCTAssertEqual(m.combinedAttentionTags(storeTags: []), [])
    }

    func testFredMailGoingStaleDropsTheUnreadCount() throws {
        var m = updated(inputs(mail: try mailbox(unread: 12)))
        XCTAssertEqual(m.badge(for: "fred")?.pill, "12")
        m.update(inputs(mail: try mailbox(unread: 12, stale: true)), now: now)
        XCTAssertFalse(isCount(m.badge(for: "fred")?.pill))
    }

    func testPerriQueueGoingStaleErroredOrLoadingDropsTheCount() {
        var m = updated(inputs(perri: 4))
        XCTAssertEqual(m.badge(for: "perri")?.pill, "4")

        m.update(inputs(perri: 4, perriStale: true), now: now)
        XCTAssertFalse(isCount(m.badge(for: "perri")?.pill), "stale")

        m.update(inputs(perri: 4), now: now)
        XCTAssertEqual(m.badge(for: "perri")?.pill, "4", "fresh again")

        m.update(inputs(perri: 4, perriError: "boom"), now: now)
        XCTAssertFalse(isCount(m.badge(for: "perri")?.pill), "error")

        m.update(inputs(perri: 4, perriLoading: true), now: now)
        XCTAssertFalse(isCount(m.badge(for: "perri")?.pill), "loading")
    }

    // MARK: - Deep links

    private func builtIn(_ tag: String) -> Focus { Focus.builtIns.first { $0.agentTag == tag }! }

    func testClickingTerisPillDeepLinksToTheTodosTab() {
        XCTAssertEqual(SidebarBadgeModel.deepLink(for: builtIn("teri")), .teriTab("todos"))
    }

    func testClickingFredsPillDeepLinksToTheInbox() {
        XCTAssertEqual(SidebarBadgeModel.deepLink(for: builtIn("fred")), .fredInbox)
    }

    func testPerriAndMotherPillsHaveNoDeepLink() {
        XCTAssertNil(SidebarBadgeModel.deepLink(for: builtIn("perri")))
        XCTAssertNil(SidebarBadgeModel.deepLink(for: builtIn("mother")))
    }

    func testDynamicFocusesHaveNoDeepLinkEvenWithATeriOrFredAgent() {
        for agent in ["teri", "fred", "cody"] {
            let dyn = Focus(id: "11111111-aaaa", agentTag: agent, projectPath: "/Users/hammer/Code/nostromo",
                            isBuiltIn: false, org: "Carefeed")
            XCTAssertNil(SidebarBadgeModel.deepLink(for: dyn), agent)
        }
    }

    // MARK: - Refresh debounce

    func testABurstOfChangesAcrossSourcesYieldsExactlyOneRefresh() {
        let a = PassthroughSubject<Void, Never>()
        let b = PassthroughSubject<Void, Never>()
        let emissions = expectation(description: "one refresh")
        emissions.assertForOverFulfill = true
        var cancellables = Set<AnyCancellable>()

        SidebarBadgeModel.debouncedRefresh(
            sources: [a.eraseToAnyPublisher(), b.eraseToAnyPublisher()],
            interval: .milliseconds(30), scheduler: DispatchQueue.main
        )
        .sink { emissions.fulfill() }
        .store(in: &cancellables)

        for i in 0..<20 { (i.isMultiple(of: 2) ? a : b).send() }

        wait(for: [emissions], timeout: 5)
        // Give any (incorrect) trailing emission a chance to surface; over-fulfilment fails the test.
        drainMain(for: 0.2)
    }
}

// MARK: - PerriQueueHealth: the signals that keep a stale/loading queue from showing as a fresh count

final class PerriQueueHealthTests: XCTestCase {

    func testAFreshStartIsLoadingNotStale() {
        let health = PerriQueueHealth()
        XCTAssertTrue(health.loading)
        XCTAssertFalse(health.stale)
    }

    func testAFrameClearsLoadingAndStale() {
        var health = PerriQueueHealth()
        health.frameArrived()
        XCTAssertFalse(health.loading)
        XCTAssertFalse(health.stale)
    }

    func testADroppedConnectionMakesTheHeldQueueStale() {
        var health = PerriQueueHealth()
        health.frameArrived()
        health.connectionChanged(false)
        XCTAssertTrue(health.stale, "the queue from a dropped connection must not look fresh")
        XCTAssertFalse(health.loading)
    }

    func testAReconnectIsLoadingUntilAFrameArrives() {
        var health = PerriQueueHealth()
        health.frameArrived()
        health.connectionChanged(false)
        health.connectionChanged(true)
        XCTAssertTrue(health.loading, "a new connection has not delivered a queue yet")
        XCTAssertFalse(health.stale)
        health.frameArrived()
        XCTAssertFalse(health.loading)
    }

    /// End to end through the provider: the exact inputs AppStore now publishes.
    func testAStaleOrLoadingQueueNeverProducesACountOnTheBadge() {
        var health = PerriQueueHealth()
        health.frameArrived()
        health.connectionChanged(false)
        let badge = BadgeProviders.perri(queueCount: 7, stale: health.stale, error: nil, loading: health.loading)
        XCTAssertFalse(String(describing: badge).contains("7"), "a stale queue must not show its old count: \(badge)")
    }
}

// MARK: - Mailbox models: which mail can be archived, and putting a message back after a disconnect

final class MailboxArchiveModelTests: XCTestCase {

    private let outlook = "https://outlook.office365.com/owa/?ItemID=AAMk1"
    private let gmail = "https://mail.google.com/mail/u/0/#inbox/18f0"

    private func decode<T: Decodable>(_ type: T.Type, _ json: String) throws -> T {
        let d = JSONDecoder()
        d.dateDecodingStrategy = .iso8601
        return try d.decode(T.self, from: Data(json.utf8))
    }

    /// `id: nil` omits the key altogether.
    private func itemJSON(id: String?, read: Bool = false, link: String? = nil, extra: String = "") -> String {
        let i = id.map { "\"id\": \"\($0)\"," } ?? ""
        let l = link.map { "\"web_link\": \"\($0)\"," } ?? ""
        return "{\(i) \(l) \(extra) \"from\": \"Ripley\", \"subject\": \"Report\", "
            + "\"received_at\": \"2026-10-10T14:00:00Z\", \"is_read\": \(read)}"
    }

    private func item(id: String?, read: Bool = false, link: String? = nil) throws -> MailboxItem {
        try decode(MailboxItem.self, itemJSON(id: id, read: read, link: link))
    }

    private func snapshot(state: String, unread: Int = 0, items: [String] = [], extra: String = "") throws -> MailboxSnapshot {
        try decode(MailboxSnapshot.self,
                   "{\(extra) \"state\": \"\(state)\", \"unread_count\": \(unread), \"items\": [\(items.joined(separator: ","))]}")
    }

    // MARK: canArchive

    func testMicrosoftMailCanBeArchivedWithAnOutlookLinkOrNoLink() throws {
        XCTAssertTrue(try item(id: "work:AAMk1", link: outlook).canArchive)
        XCTAssertTrue(try item(id: "AAMk1").canArchive)
    }

    func testGoogleMailCannotBeArchived() throws {
        XCTAssertFalse(try item(id: "home:18f0", link: gmail).canArchive)
    }

    func testOnlyTheLinksHostMarksMailAsGoogle() throws {
        let link = "https://outlook.office365.com/owa/?ref=mail.google.com"
        XCTAssertTrue(try item(id: "AAMk1", link: link).canArchive)
    }

    func testMailWithoutAProviderIdCannotBeArchivedEvenWithAnOutlookLink() throws {
        for wireId in [nil, ""] as [String?] {
            for link in [outlook, gmail, nil] as [String?] {
                let mail = try item(id: wireId, link: link)
                XCTAssertFalse(mail.canArchive, "id: \(String(describing: wireId)), link: \(String(describing: link))")
            }
        }
    }

    // MARK: wire compatibility

    func testAnOldDaemonsSnapshotStillDecodes() throws {
        let snap = try decode(MailboxSnapshot.self,
                              "{\"unread_count\": 1, \"items\": [\(itemJSON(id: "AAMk1", link: outlook))]}")
        XCTAssertEqual(snap.items.map(\.id), ["AAMk1"])
        XCTAssertEqual(snap.items.first?.canArchive, true)
        XCTAssertEqual(snap.state, .fresh)
    }

    func testANewerDaemonsUnknownKeysAreIgnored() throws {
        let archive = "\"archive\": {\"supported\": true, \"folder\": \"Archive\"},"
        let snap = try snapshot(state: "fresh", unread: 1,
                                items: [itemJSON(id: "AAMk1", link: outlook, extra: archive)],
                                extra: "\(archive) \"some_future_key\": [1, 2],")
        XCTAssertEqual(snap.items.map(\.id), ["AAMk1"])
        XCTAssertEqual(snap.items.first?.canArchive, true)
        XCTAssertEqual(snap.unreadCount, 1)
    }

    // MARK: restoring

    func testRestoringUnreadMailPutsItBackAndCountsIt() throws {
        let before = try snapshot(state: "fresh", unread: 3, items: [itemJSON(id: "a")])
        let after = before.restoring(try item(id: "b", link: outlook))
        XCTAssertEqual(after.items.map(\.id).sorted(), ["a", "b"])
        XCTAssertEqual(after.items.first { $0.id == "b" }?.webLink, outlook)
        XCTAssertEqual(after.items.first { $0.id == "b" }?.isRead, false)
        XCTAssertEqual(after.unreadCount, 4)
        XCTAssertEqual(before.items.map(\.id), ["a"], "the original snapshot is untouched")
        XCTAssertEqual(before.unreadCount, 3)
    }

    func testRestoringReadMailPutsItBackWithoutChangingTheUnreadCount() throws {
        let before = try snapshot(state: "fresh", unread: 3, items: [itemJSON(id: "a")])
        let after = before.restoring(try item(id: "b", read: true))
        XCTAssertEqual(after.items.map(\.id).sorted(), ["a", "b"])
        XCTAssertEqual(after.unreadCount, 3)
    }

    func testRestoringMailThatIsAlreadyListedChangesNothing() throws {
        for state in ["fresh", "stale"] {
            let before = try snapshot(state: state, unread: 3, items: [itemJSON(id: "a", read: true)])
            let after = before.restoring(try item(id: "a"))
            XCTAssertEqual(after.items.map(\.id), ["a"], state)
            XCTAssertEqual(after.items.first?.isRead, true, "the listed copy wins")
            XCTAssertEqual(after.unreadCount, 3, state)
            XCTAssertEqual(after.state, before.state, state)
        }
    }

    func testRestoringIntoAnEmptyMailboxMakesItFresh() throws {
        for read in [false, true] {
            let after = try snapshot(state: "empty").restoring(try item(id: "a", read: read))
            XCTAssertEqual(after.state, .fresh, "read: \(read)")
            XCTAssertEqual(after.items.map(\.id), ["a"])
            XCTAssertEqual(after.unreadCount, read ? 0 : 1)
        }
    }

    func testRestoringLeavesEveryOtherStateAsItWas() throws {
        let states = ["loading", "fresh", "stale", "not_configured", "unauthenticated", "rate_limited", "error"]
        for state in states {
            let before = try snapshot(state: state)
            XCTAssertEqual(before.restoring(try item(id: "a")).state, before.state, state)
        }
    }

    func testRestoringPreservesTheRestOfTheSnapshot() throws {
        let extra = """
        "generated_at": "2026-10-10T15:00:00Z", "stale": true, "error": "disconnected",
        "updated_at": "2026-10-10T14:55:00Z", "retry_at": "2026-10-10T15:05:00Z",
        "auth_prompt": {"verification_uri": "https://microsoft.com/devicelogin", "user_code": "ABCD-1234",
                        "expires_at": "2026-10-10T15:15:00Z", "kind": "device_code", "account": "work"},
        """
        let before = try snapshot(state: "rate_limited", extra: extra)
        let after = before.restoring(try item(id: "a"))

        XCTAssertNotNil(after.generatedAt)
        XCTAssertEqual(after.generatedAt, before.generatedAt)
        XCTAssertTrue(after.stale)
        XCTAssertEqual(after.error, "disconnected")
        XCTAssertNotNil(after.updatedAt)
        XCTAssertEqual(after.updatedAt, before.updatedAt)
        XCTAssertNotNil(after.retryAt)
        XCTAssertEqual(after.retryAt, before.retryAt)
        XCTAssertEqual(after.authPrompt?.userCode, "ABCD-1234")
        XCTAssertEqual(after.authPrompt?.verificationUri, "https://microsoft.com/devicelogin")
        XCTAssertEqual(after.authPrompt?.expiresAt, before.authPrompt?.expiresAt)
        XCTAssertEqual(after.authPrompt?.account, "work")
        XCTAssertEqual(after.state, .rateLimited)
    }
}
