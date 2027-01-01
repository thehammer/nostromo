import XCTest
import NostromoKit

// Two kinds of test. The source-as-text ones are fitness functions (same pattern
// as DynamicFocusViewWiringTests): they pin that `AppStore.handle(_:)` forwards
// the Teri/Fred work frames to `WorkStore.shared`, without which the daemon's
// data would decode and then go nowhere. The `fredArchive` ones are behavioural:
// `AppStore.swift` is compiled into the test bundle, so they drive
// `AppStore.shared` and observe the app's one `FredArchiveStore`.
// Synthetic data only.
final class TeriFredWiringTests: XCTestCase {

    func testAppStoreForwardsWorkFramesToWorkStore() throws {
        let source = try Self.source("Data/AppStore.swift")
        for (frame, call) in [
            (".workSourceStatus", "WorkStore.shared.apply(status:"),
            (".workSnapshot", "WorkStore.shared.apply(snapshot:"),
            (".teriPicks", "WorkStore.shared.apply(picks:"),
            (".workDetail", "WorkStore.shared.resolve(requestId:"),
            (".workSendPreview", "WorkStore.shared.resolve(requestId:"),
            (".workSendResult", "WorkStore.shared.resolve(requestId:"),
        ] {
            XCTAssertTrue(source.contains("case \(frame)"), "AppStore.handle must handle \(frame)")
            XCTAssertTrue(source.contains(call), "AppStore.handle must call \(call) for \(frame)")
        }
    }

    func testClientAddsTheWorkTopicOnlyForADaemonThatAdvertisesIt() throws {
        let source = try Self.source("Data/NostromodClient.swift")
        XCTAssertTrue(source.contains(#"featureTopics: [String: String] = ["work": "work", "model": "model","#),
                      "the work topic must be tied to the `work` Welcome feature (and `model` to its own)")
        XCTAssertFalse(source.contains(#""teri", "work""#),
                       "the first subscribe must not name `work`: an older daemon drops the connection")
    }

    func testAppStoreFailsPendingWorkRequestsOnDisconnectAndResetsTheStoreOnConnect() throws {
        let source = try Self.source("Data/AppStore.swift")
        XCTAssertTrue(source.contains("WorkStore.shared.failPendingRequests(reason:"))
        XCTAssertTrue(source.contains("WorkStore.shared.reset()"))
    }

    func testFocusCreatedSelectionIsGatedOnThisClientsId() throws {
        let source = try Self.source("Data/AppStore.swift")
        XCTAssertTrue(source.contains("meta.selectForClient == client.clientId"))
    }

    func testMakeLeafViewRoutesTheNativeTeriAndFredPanes() throws {
        let source = try Self.source("UI/Views/DynamicFocusView.swift")
        XCTAssertTrue(source.contains(#"paneId == "teri_surface""#))
        XCTAssertTrue(source.contains("TeriBindings.makeSurface(focus: focus)"))
        XCTAssertTrue(source.contains(#"paneId == "fred_hud""#))
        XCTAssertTrue(source.contains("FredBindings.makeSurface(focus: focus)"))
    }

    func testBindingsHostTheTeriSurfaceOnTheSharedStoreAndTheFredHUD() throws {
        let teri = try Self.source("UI/Views/TeriBindings.swift")
        XCTAssertTrue(teri.contains("TeriSurfaceView(store: WorkStore.shared)"))
        XCTAssertTrue(teri.contains("WorkStore.shared.sendFrame"), "outgoing work frames must reach the daemon client")
        XCTAssertTrue(teri.contains("WorkStore.shared.setConnected"), "the store must follow the connection")
        XCTAssertFalse(teri.contains("TeriTodosPanel"), "the old SwiftUI todo panel is gone")
        let fred = try Self.source("UI/Views/FredBindings.swift")
        XCTAssertTrue(fred.contains("FredSurfaceView("))
    }

    /// Retry on a stale or failed Fred pane asks the daemon to fetch now with the
    /// existing refresh frame (its wire shape is pinned in WorkWireDecodingTests).
    /// `FredBindings` needs the app's live store, so this is a source-as-text pin.
    func testFredBindingsRetrySendsTheFredRefreshFrameToTheDaemon() throws {
        let fred = try Self.source("UI/Views/FredBindings.swift")
        XCTAssertTrue(fred.contains("onRetry:"), "the Fred surface must be given a Retry handler")
        XCTAssertTrue(fred.contains("store.client.send(.refresh(source: nil, fred: true))"),
                      "Retry sends the refresh frame with fred: true to the daemon")
    }

    /// Retry on one source's header and "Fred came on screen" send the refresh frame naming the source and the
    /// reason (the wire shape is pinned in WorkWireDecodingTests). `FredBindings` needs the app's live store,
    /// so this is a source-as-text pin.
    func testFredBindingsNameTheSourceAndReasonOnRetryAndOnOpened() throws {
        let fred = try Self.source("UI/Views/FredBindings.swift")
        XCTAssertTrue(fred.contains("fredSource: kind, fredReason: .retry"),
                      "a source's Retry wakes that source with reason retry")
        XCTAssertTrue(fred.contains("fredSource: .calendar, fredReason: .opened"),
                      "Fred coming on screen asks for a calendar refresh with reason opened")
    }

    /// Every window's surface is given the app's one archive store; without it the surface offers no archive.
    /// `FredBindings` needs the app's live store, so this is a source-as-text pin.
    func testFredBindingsGiveEverySurfaceTheSharedArchiveStore() throws {
        let fred = try Self.source("UI/Views/FredBindings.swift")
        XCTAssertTrue(fred.contains("archive: MainActor.assumeIsolated { store.fredArchive }"),
                      "the Fred surface must be given the app's archive store")
        XCTAssertFalse(fred.contains("FredArchiveStore("), "a per-window store would split the archive record")
    }

    /// The archive consent state (what the daemon may do, and a sign-in prompt in progress) reaches the surface
    /// on first build. `FredBindings` needs the app's live store, so this and the two below are source-as-text pins.
    func testFredBindingsBuildTheSurfaceWithTheStoresArchiveConsentState() throws {
        let initial = try Self.fredBindingsParts().initial
        for (label, property) in [("archiveCapability", "fredArchiveCapability"), ("archivePrompt", "fredArchivePrompt"),
                                  ("archiveMessage", "fredArchiveMessage")] {
            XCTAssertNotNil(initial.range(of: "\\b\(label):\\s*store\\.\(property)\\b", options: .regularExpression),
                            "the first model must take \(label) from store.\(property)")
        }
    }

    /// A change to either one rebuilds the model. `@Published` publishes before the property changes, so the
    /// rebuild must use the emitted values: reading the store there would show the previous state.
    func testFredBindingsRebuildTheModelFromTheEmittedArchiveConsentState() throws {
        let parts = try Self.fredBindingsParts()
        for property in ["fredArchiveCapability", "fredArchivePrompt", "fredArchiveMessage"] {
            XCTAssertNotNil(parts.publishers.range(of: "store\\.\\$\(property)\\b", options: .regularExpression),
                            "the surface must observe store.$\(property)")
        }
        XCTAssertNil(parts.rebuild.range(of: #"\bstore\s*\.|\bAppStore\b"#, options: .regularExpression),
                     "the rebuild must use the emitted values, not re-read the store")
        for label in ["archiveCapability", "archivePrompt", "archiveMessage"] {
            // An emitted value: present, and neither a default nor carried over from the old model.
            let emitted = "\\b\(label):\\s*(?!nil\\b|surface\\b)[A-Za-z_$]"
            XCTAssertNotNil(parts.rebuild.range(of: emitted, options: .regularExpression),
                            "the rebuilt model must include the emitted \(label)")
        }
    }

    /// Without these actions the surface offers no way to enable or turn off archive.
    func testFredBindingsWireArchiveConsentActionsToTheStore() throws {
        let fred = try Self.source("UI/Views/FredBindings.swift")
        XCTAssertNotNil(try Self.fredBindingsParts().initial.range(of: #"\barchiveConsent:"#, options: .regularExpression),
                        "the surface must be given the consent actions")
        for (label, call) in [("grant", "requestFredArchiveConsent"), ("turnOff", "turnOffFredArchive")] {
            let wired = "\\b\(label):\\s*\\{[^{}]*?\\bstore\\.\(call)\\(\\)\\s*\\}"
            XCTAssertNotNil(fred.range(of: wired, options: .regularExpression), "\(label) must call store.\(call)()")
        }
    }

    // MARK: - Fred archive: availability

    @MainActor
    func testArchiveIsDisconnectedWithoutAConnectionEvenWhenTheMailboxGrantsIt() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        XCTAssertEqual(store.fredArchive.availability, .disconnected)

        try applyMailbox(archive: "granted")

        XCTAssertEqual(store.fredArchive.availability, .disconnected)
    }

    @MainActor
    func testArchiveIsReadyWhenConnectedAndGrantedInEitherOrder() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }

        try applyMailbox(archive: "granted")
        store.setDaemonConnectedForTesting(true)
        XCTAssertEqual(store.fredArchive.availability, .ready, "granted, then connected")

        store.resetFredArchiveForTesting()
        store.setDaemonConnectedForTesting(true)
        try applyMailbox(archive: "granted")
        XCTAssertEqual(store.fredArchive.availability, .ready, "connected, then granted")
    }

    @MainActor
    func testArchiveNeedsConsentWhenConnectedWithoutAGrant() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }

        store.setDaemonConnectedForTesting(true)
        XCTAssertEqual(store.fredArchive.availability, .needsConsent, "no mailbox at all")

        for status in ["needs_consent", "off", "declined", "admin_approval_required", nil] as [String?] {
            try applyMailbox(archive: "granted")
            XCTAssertEqual(store.fredArchive.availability, .ready)

            try applyMailbox(archive: status)

            XCTAssertEqual(store.fredArchive.availability, .needsConsent,
                           status ?? "no archive key (an older daemon)")
        }
    }

    @MainActor
    func testArchiveFollowsTheConnectionAsItDropsAndReturns() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        try applyMailbox(archive: "granted")
        store.setDaemonConnectedForTesting(true)

        store.setDaemonConnectedForTesting(false)
        XCTAssertEqual(store.fredArchive.availability, .disconnected)

        store.setDaemonConnectedForTesting(true)
        XCTAssertEqual(store.fredArchive.availability, .ready)

        store.daemonDisconnectedForTesting()
        XCTAssertEqual(store.fredArchive.availability, .disconnected)
    }

    // MARK: - Fred archive: the daemon's answers

    @MainActor
    func testASuccessfulArchiveAnswerKeepsTheMessageArchivedWithNoNotice() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        let requestId = try archiveOneMessage()

        answer(requestId, .archive, ok: true)

        XCTAssertTrue(store.fredArchive.wasArchived(Self.messageId))
        XCTAssertNil(store.fredArchive.notice(for: Self.windowId))
    }

    @MainActor
    func testEveryArchiveRefusalPutsTheMessageBackAndSaysWhy() throws {
        let store = AppStore.shared
        defer { store.resetFredArchiveForTesting() }
        let cases: [(FredArchiveResult.Reason, String)] = [
            (.needsPermission, FredArchiveWording.permission),
            (.alreadyGone, FredArchiveWording.gone),
            (.notInInbox, FredArchiveWording.gone),
            (.throttled, FredArchiveWording.throttled),
            (.serverError, FredArchiveWording.server),
            (.network, FredArchiveWording.network),
            (.signInExpired, FredArchiveWording.signInExpired),
            (.notOperatorApp, FredArchiveWording.server),
            (.invalidRequest, FredArchiveWording.server),
            (.notMicrosoft, FredArchiveWording.server),
            (.undoNotAllowed, FredArchiveWording.server),
            (.inArchiveFolder, FredArchiveWording.server),
            (.unconfirmed, FredArchiveWording.server),
            (.unknown, FredArchiveWording.server),
        ]
        for (reason, text) in cases {
            store.resetFredArchiveForTesting()
            let requestId = try archiveOneMessage()

            answer(requestId, .archive, ok: false, reason: reason)

            XCTAssertFalse(store.fredArchive.wasArchived(Self.messageId), "\(reason)")
            XCTAssertEqual(store.fredArchive.notice(for: Self.windowId)?.text, text, "\(reason)")
        }
    }

    @MainActor
    func testASuccessfulUndoAnswerMovesTheMessageBack() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        let requestId = try archiveOneMessage()
        XCTAssertTrue(store.fredArchive.undo())

        answer(requestId, .undo, ok: true)

        XCTAssertFalse(store.fredArchive.wasArchived(Self.messageId))
        XCTAssertNil(store.fredArchive.notice(for: Self.windowId))
    }

    @MainActor
    func testAnUndoOfAMessageThatIsAlreadyGoneSaysSo() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        let requestId = try archiveOneMessage()
        XCTAssertTrue(store.fredArchive.undo())

        answer(requestId, .undo, ok: false, reason: .alreadyGone)

        XCTAssertFalse(store.fredArchive.wasArchived(Self.messageId))
        XCTAssertEqual(store.fredArchive.notice(for: Self.windowId)?.text, FredArchiveWording.undoGone)
    }

    @MainActor
    func testAnyOtherUndoRefusalGivesUpAndLeavesTheMessageArchived() throws {
        let store = AppStore.shared
        defer { store.resetFredArchiveForTesting() }
        let reasons: [FredArchiveResult.Reason] = [
            .inArchiveFolder, .needsPermission, .notInInbox, .throttled, .serverError, .network,
            .signInExpired, .notOperatorApp, .invalidRequest, .notMicrosoft, .undoNotAllowed,
        ]
        for reason in reasons {
            store.resetFredArchiveForTesting()
            let requestId = try archiveOneMessage()
            XCTAssertTrue(store.fredArchive.undo(), "\(reason)")

            answer(requestId, .undo, ok: false, reason: reason)

            XCTAssertTrue(store.fredArchive.wasArchived(Self.messageId), "\(reason)")
            XCTAssertFalse(store.fredArchive.isMovingBack(Self.messageId), "\(reason)")
            XCTAssertEqual(store.fredArchive.notice(for: Self.windowId)?.text,
                           FredArchiveWording.undoGaveUp, "\(reason)")
        }
    }

    /// Where the message ended up is not known, so the app neither claims it is in Archive nor keeps it archived.
    @MainActor
    func testAnUndoThatCannotBeConfirmedSaysToCheckBothFoldersAndNoLongerCountsAsArchived() throws {
        let store = AppStore.shared
        defer { store.resetFredArchiveForTesting() }
        let reasons: [FredArchiveResult.Reason] = [.unconfirmed, .unknown]
        for reason in reasons {
            store.resetFredArchiveForTesting()
            let requestId = try archiveOneMessage()
            XCTAssertTrue(store.fredArchive.undo(), "\(reason)")

            answer(requestId, .undo, ok: false, reason: reason)

            let notice = store.fredArchive.notice(for: Self.windowId)
            XCTAssertEqual(notice?.text,
                           "Couldn't confirm the move back. Check your Inbox and your Archive folder.", "\(reason)")
            XCTAssertEqual(notice?.action, .openInOutlook, "\(reason)")
            XCTAssertFalse(store.fredArchive.wasArchived(Self.messageId), "\(reason)")
            XCTAssertFalse(store.fredArchive.isMovingBack(Self.messageId), "\(reason)")
        }
    }

    @MainActor
    func testAnUndoAnswerIsNeverTakenAsTheArchivesAnswer() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        let requestId = try archiveOneMessage()

        answer(requestId, .undo, ok: true)
        answer(requestId, .undo, ok: false, reason: .network)

        XCTAssertTrue(store.fredArchive.wasArchived(Self.messageId))
        XCTAssertNil(store.fredArchive.notice(for: Self.windowId))

        answer(requestId, .archive, ok: false, reason: .throttled)
        XCTAssertEqual(store.fredArchive.notice(for: Self.windowId)?.text, FredArchiveWording.throttled,
                       "the archive was still waiting for its own answer")
    }

    @MainActor
    func testAnAnswerForAnOperationThisAppDoesNotKnowIsIgnored() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        let requestId = try archiveOneMessage()

        answer(requestId, .unknown, ok: false, reason: .network)

        XCTAssertTrue(store.fredArchive.wasArchived(Self.messageId))
        XCTAssertNil(store.fredArchive.notice(for: Self.windowId))
    }

    // MARK: - Fred archive: a send that fails

    @MainActor
    func testAnArchiveTheClientCannotSendComesBackWithTheNetworkNotice() throws {
        let store = AppStore.shared
        defer { store.resetFredArchiveForTesting() }
        let senders: [(String, ((FredArchiveResult.Op, String, String) -> Bool)?)] = [
            ("the real client with no socket", nil),
            ("a sender that fails", { _, _, _ in false }),
        ]
        for (name, sender) in senders {
            store.resetFredArchiveForTesting()
            try makeArchiveReady()
            store.fredArchiveSender = sender

            _ = store.fredArchive.commit(Self.message, origin: .swipe, windowId: Self.windowId)
            drainMainQueue()

            XCTAssertFalse(store.fredArchive.wasArchived(Self.messageId), name)
            XCTAssertEqual(store.fredArchive.notice(for: Self.windowId)?.text,
                           FredArchiveWording.network, name)
        }
    }

    @MainActor
    func testAnUndoThatCannotBeSentIsRefusedAndNothingStartsMovingBack() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        _ = try archiveOneMessage()
        store.fredArchiveSender = { _, _, _ in false }

        XCTAssertFalse(store.fredArchive.undo())

        XCTAssertFalse(store.fredArchive.isMovingBack(Self.messageId))
        XCTAssertTrue(store.fredArchive.wasArchived(Self.messageId))
    }

    // MARK: - Fred archive: a disconnect before the answer (AC29)

    @MainActor
    func testADisconnectPutsAnUnansweredUnreadMessageBackAndCountsItAgain() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        try archive([Self.unreadRow], from: [Self.unreadRow, Self.otherRow], unread: 2)
        try applyMailbox(archive: "granted", rows: [Self.otherRow], unread: 1)

        disconnect()

        XCTAssertEqual(mailboxIds(), [Self.otherRow.id, Self.unreadRow.id].sorted())
        XCTAssertEqual(store.fredMailbox?.unreadCount, 2)
        let restored = store.fredMailbox?.items.first { $0.id == Self.unreadRow.id }
        XCTAssertEqual(restored?.subject, Self.unreadRow.subject)
        XCTAssertEqual(restored?.isRead, false)
        XCTAssertFalse(store.fredArchive.wasArchived(Self.unreadRow.id))
    }

    @MainActor
    func testADisconnectPutsAnUnansweredReadMessageBackWithoutChangingTheUnreadCount() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        try archive([Self.readRow], from: [Self.readRow, Self.otherRow], unread: 1)
        try applyMailbox(archive: "granted", rows: [Self.otherRow], unread: 1)

        disconnect()

        XCTAssertEqual(mailboxIds(), [Self.otherRow.id, Self.readRow.id].sorted())
        XCTAssertEqual(store.fredMailbox?.unreadCount, 1)
        XCTAssertFalse(store.fredArchive.wasArchived(Self.readRow.id))
    }

    @MainActor
    func testADisconnectNeverRestoresAConfirmedArchiveEvenWithItsUndoUnanswered() throws {
        let store = AppStore.shared
        defer { store.resetFredArchiveForTesting() }
        for undoSent in [false, true] {
            store.resetFredArchiveForTesting()
            let sent = try archive([Self.unreadRow], from: [Self.unreadRow, Self.otherRow], unread: 2)
            answer(try XCTUnwrap(sent.requests.first), .archive, ok: true)
            try applyMailbox(archive: "granted", rows: [Self.otherRow], unread: 1)
            if undoSent { XCTAssertTrue(store.fredArchive.undo()) }

            disconnect()

            XCTAssertEqual(mailboxIds(), [Self.otherRow.id], "undo sent: \(undoSent)")
            XCTAssertEqual(store.fredMailbox?.unreadCount, 1, "undo sent: \(undoSent)")
        }
    }

    @MainActor
    func testADisconnectBeforeTheRowHasLeftTheMailboxDoesNotListOrCountItTwice() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        try archive([Self.unreadRow], from: [Self.unreadRow, Self.otherRow], unread: 2)

        disconnect()

        XCTAssertEqual(mailboxIds(), [Self.otherRow.id, Self.unreadRow.id].sorted())
        XCTAssertEqual(store.fredMailbox?.unreadCount, 2)
    }

    @MainActor
    func testADisconnectPutsEveryUnansweredArchiveBack() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        let rows = [Self.unreadRow, Self.readRow, Self.otherRow]
        try archive([Self.unreadRow, Self.readRow], from: rows, unread: 2)
        try applyMailbox(archive: "granted", rows: [Self.otherRow], unread: 1)

        disconnect()

        XCTAssertEqual(mailboxIds(), rows.map(\.id).sorted())
        XCTAssertEqual(store.fredMailbox?.unreadCount, 2)
        XCTAssertFalse(store.fredArchive.wasArchived(Self.unreadRow.id))
        XCTAssertFalse(store.fredArchive.wasArchived(Self.readRow.id))
    }

    @MainActor
    func testAfterARestoreTheNextMailboxWinsAndNothingIsResentOrRestoredAgain() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        let sent = try archive([Self.unreadRow], from: [Self.unreadRow, Self.otherRow], unread: 2)
        try applyMailbox(archive: "granted", rows: [Self.otherRow], unread: 1)
        disconnect()
        XCTAssertEqual(mailboxIds(), [Self.otherRow.id, Self.unreadRow.id].sorted())

        store.setDaemonConnectedForTesting(true)
        drainMainQueue()
        try applyMailbox(archive: "granted", rows: [Self.otherRow], unread: 1)
        drainMainQueue()

        XCTAssertEqual(mailboxIds(), [Self.otherRow.id])
        XCTAssertEqual(store.fredMailbox?.unreadCount, 1)

        disconnect()

        XCTAssertEqual(mailboxIds(), [Self.otherRow.id])
        XCTAssertEqual(store.fredMailbox?.unreadCount, 1)
        XCTAssertEqual(sent.requests.count, 1, "nothing is resent")
    }

    // MARK: - Fred archive helpers

    private static let messageId = "work:synthetic-message-1"
    private static let windowId = "synthetic-window-1"
    private static let message = FredArchiveMessage(id: messageId, subject: "Synthetic subject")

    private struct Row {
        let id: String
        let subject: String
        let isRead: Bool
    }

    private static let unreadRow = Row(id: "work:synthetic-unread", subject: "Synthetic unread", isRead: false)
    private static let readRow = Row(id: "work:synthetic-read", subject: "Synthetic read", isRead: true)
    private static let otherRow = Row(id: "work:synthetic-other", subject: "Synthetic other", isRead: false)

    /// A `fred_state` frame whose mailbox reports `archive` as given (nil leaves the key out),
    /// listing `rows` with `unread` as its `unread_count`.
    @MainActor
    private func applyMailbox(archive status: String?, rows: [Row] = [], unread: Int = 0) throws {
        var mailbox: [String: Any] = [
            "unread_count": unread,
            "items": rows.map { row -> [String: Any] in
                ["id": row.id, "from": "Synthetic Sender", "subject": row.subject, "is_read": row.isRead]
            },
        ]
        if let status { mailbox["archive"] = ["status": status] }
        let object: [String: Any] = ["type": "fred_state", "mailbox": mailbox, "calendar": [String: Any]()]
        let raw = try JSONSerialization.data(withJSONObject: object)
        let frame = NostromodClient(socketPath: "/dev/null").decode(type_: "fred_state", json: object, raw: raw)
        guard case .fredState = frame else { return XCTFail("got \(frame)") }
        AppStore.shared.applyForTesting(frame)
    }

    /// Connected and granted, with any queued connection deliveries already run.
    @MainActor
    private func makeArchiveReady() throws {
        AppStore.shared.setDaemonConnectedForTesting(true)
        try applyMailbox(archive: "granted")
        drainMainQueue()
        XCTAssertEqual(AppStore.shared.fredArchive.availability, .ready)
    }

    /// Archives `message` through a capturing sender and returns the request id that was sent.
    @MainActor
    private func archiveOneMessage() throws -> String {
        let store = AppStore.shared
        try makeArchiveReady()
        var sent: [(op: FredArchiveResult.Op, requestId: String, messageId: String)] = []
        store.fredArchiveSender = { op, requestId, messageId in
            sent.append((op, requestId, messageId))
            return true
        }
        XCTAssertEqual(store.fredArchive.commit(Self.message, origin: .swipe, windowId: Self.windowId), .sent)
        XCTAssertEqual(sent.map(\.op), [.archive])
        XCTAssertEqual(sent.map(\.messageId), [Self.messageId])
        return try XCTUnwrap(sent.first).requestId
    }

    /// What the capturing sender was asked to archive, including anything sent later.
    private final class SentArchives {
        var requests: [String] = []
    }

    /// Lists `rows`, then archives each of `targets` through a capturing sender that reports success.
    @MainActor
    @discardableResult
    private func archive(_ targets: [Row], from rows: [Row], unread: Int) throws -> SentArchives {
        let store = AppStore.shared
        try makeArchiveReady()
        try applyMailbox(archive: "granted", rows: rows, unread: unread)
        let sent = SentArchives()
        store.fredArchiveSender = { op, requestId, _ in
            if op == .archive { sent.requests.append(requestId) }
            return true
        }
        for row in targets {
            let message = FredArchiveMessage(id: row.id, subject: row.subject)
            XCTAssertEqual(store.fredArchive.commit(message, origin: .swipe, windowId: Self.windowId), .sent)
        }
        XCTAssertEqual(sent.requests.count, targets.count)
        return sent
    }

    @MainActor
    private func disconnect() {
        AppStore.shared.daemonDisconnectedForTesting()
        drainMainQueue()
    }

    @MainActor
    private func mailboxIds() -> [String] {
        (AppStore.shared.fredMailbox?.items.map(\.id) ?? []).sorted()
    }

    @MainActor
    private func answer(_ requestId: String, _ op: FredArchiveResult.Op, ok: Bool, reason: FredArchiveResult.Reason? = nil) {
        AppStore.shared.applyForTesting(.fredArchiveResult(
            FredArchiveResult(requestId: requestId, op: op, ok: ok, reason: reason)))
    }

    private func drainMainQueue() {
        let drained = expectation(description: "main queue drained")
        DispatchQueue.main.async { drained.fulfill() }
        wait(for: [drained], timeout: 2)
    }

    // MARK: - Helpers

    /// `FredBindings.swift` split into the first build of the surface, the publishers it observes, and the
    /// closure that rebuilds the model when one of them emits.
    private static func fredBindingsParts() throws -> (initial: String, publishers: String, rebuild: String) {
        let fred = try source("UI/Views/FredBindings.swift")
        let observed = try XCTUnwrap(fred.range(of: "Publishers."), "the surface must observe the store")
        let sink = try XCTUnwrap(fred.range(of: ".sink", range: observed.upperBound..<fred.endIndex))
        let end = try XCTUnwrap(fred.range(of: ".store(in:", range: sink.upperBound..<fred.endIndex))
        return (String(fred[..<observed.lowerBound]),
                String(fred[observed.lowerBound..<sink.lowerBound]),
                String(fred[sink.upperBound..<end.lowerBound]))
    }

    private static func source(_ relative: String) throws -> String {
        let root = URL(fileURLWithPath: #filePath)   // …/macOS/NostromoTests/TeriFredWiringTests.swift
            .deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("Nostromo")
        return try String(contentsOf: root.appendingPathComponent(relative), encoding: .utf8)
    }
}
