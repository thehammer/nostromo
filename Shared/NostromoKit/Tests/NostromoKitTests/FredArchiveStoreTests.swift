import Combine
import XCTest
@testable import NostromoKit

/// Fake clock and scheduler in one: time moves only when a test says so.
private final class ArchiveTestTime {
    private struct Entry {
        let id: Int
        let due: Date
        let action: @MainActor () -> Void
    }

    private(set) var now = Date(timeIntervalSince1970: 1_000_000)
    private var entries: [Entry] = []
    private var nextId = 0

    func schedule(_ delay: TimeInterval, _ action: @escaping @MainActor () -> Void) -> AnyCancellable {
        let id = nextId
        nextId += 1
        entries.append(Entry(id: id, due: now.addingTimeInterval(delay), action: action))
        return AnyCancellable { [weak self] in self?.entries.removeAll { $0.id == id } }
    }

    /// Moves time forward, firing due timers in order.
    @MainActor func advance(_ seconds: TimeInterval) {
        let target = now.addingTimeInterval(seconds)
        while let next = entries.filter({ $0.due <= target })
            .min(by: { ($0.due, $0.id) < ($1.due, $1.id) }) {
            entries.removeAll { $0.id == next.id }
            now = max(now, next.due)
            next.action()
        }
        now = target
    }

    /// Moves the clock while the timers run late.
    func advanceClockOnly(_ seconds: TimeInterval) {
        now = now.addingTimeInterval(seconds)
    }
}

@MainActor
private final class Rig {
    struct Archive {
        let requestId: String
        let messageId: String
        let origin: FredArchiveOrigin
        let committedAt: Date
    }
    struct Undo: Equatable {
        let requestId: String
        let messageId: String
    }
    struct Announcement: Equatable {
        let text: String
        let windowId: String
    }

    let time = ArchiveTestTime()
    var archives: [Archive] = []
    var undos: [Undo] = []
    var announcements: [Announcement] = []
    var lost: [String] = []
    var archiveSendSucceeds = true
    var undoSendSucceeds = true
    private(set) var store: FredArchiveStore!

    init(_ availability: FredArchiveStoreAvailability = .ready) {
        let time = self.time
        store = FredArchiveStore(
            clock: { time.now },
            after: { time.schedule($0, $1) },
            sendArchive: { [unowned self] requestId, messageId, origin, committedAt in
                guard archiveSendSucceeds else { return false }
                archives.append(Archive(requestId: requestId, messageId: messageId,
                                        origin: origin, committedAt: committedAt))
                return true
            },
            sendUndo: { [unowned self] requestId, messageId in
                guard undoSendSucceeds else { return false }
                undos.append(Undo(requestId: requestId, messageId: messageId))
                return true
            })
        store.onAnnouncement = { [unowned self] text, windowId in
            announcements.append(Announcement(text: text, windowId: windowId))
        }
        store.onLost = { [unowned self] in lost.append($0) }
        store.setAvailability(availability)
    }

    @discardableResult
    func commit(_ id: String = "m1", subject: String = "Lunch", origin: FredArchiveOrigin = .swipe,
                window: String = "w1") -> FredArchiveCommitResult {
        store.commit(FredArchiveMessage(id: id, subject: subject), origin: origin, windowId: window)
    }

    /// Answers the most recent archive request for the message (`m1` unless named).
    func answer(_ outcome: FredArchiveOutcome) { answer("m1", outcome) }

    func answer(_ messageId: String, _ outcome: FredArchiveOutcome) {
        store.archiveOutcome(requestId: requestId(messageId), outcome)
    }

    func answerUndo(_ outcome: FredUndoOutcome) { answerUndo("m1", outcome) }

    func answerUndo(_ messageId: String, _ outcome: FredUndoOutcome) {
        store.undoOutcome(requestId: requestId(messageId), outcome)
    }

    private func requestId(_ messageId: String) -> String {
        archives.last { $0.messageId == messageId }?.requestId ?? "never-sent"
    }
}

private let permissionText = "Archive needs permission to change your mailbox. Grant permission…"
private let goneText = "This message was already moved or deleted in another app."
private let throttledText = "Outlook is busy. Try again in a minute."
private let serverText = "Outlook couldn't archive this right now. Try again."
private let networkText = "Couldn't reach Outlook. The message is still in your Inbox."
private let signInText = "Fred's Microsoft sign-in has expired. Sign in again…"
private let lostText = "Lost connection to nostromd before the archive was confirmed. "
    + "The Inbox will show the real state when it reconnects."
private let undoGoneText = "Couldn't move it back: the message was moved or deleted in another app."
private let undoGaveUpText = "Couldn't move it back to your Inbox. It's in your Archive folder."
private let undoUnconfirmedText = "Couldn't confirm the move back. Check your Inbox and your Archive folder."

@MainActor
final class FredArchiveStoreTests: XCTestCase {

    // MARK: - Commit and availability

    func testCommitWhenReadySendsTheMessageWithItsOriginAndCommitTime() {
        let origins: [FredArchiveOrigin] = [.swipe, .menu, .keyboard, .detail, .accessibility]
        let rig = Rig()
        for (index, origin) in origins.enumerated() {
            rig.time.advance(1)
            let committedAt = rig.time.now

            XCTAssertEqual(rig.commit("m\(index)", origin: origin), .sent)

            XCTAssertEqual(rig.archives.last?.messageId, "m\(index)")
            XCTAssertEqual(rig.archives.last?.origin, origin)
            XCTAssertEqual(rig.archives.last?.committedAt, committedAt)
        }
        XCTAssertEqual(Set(rig.archives.map(\.requestId)).count, origins.count, "request ids are unique")
    }

    func testStoreStartsDisconnected() {
        let store = FredArchiveStore(clock: { Date(timeIntervalSince1970: 0) },
                                     after: { _, _ in AnyCancellable {} },
                                     sendArchive: { _, _, _, _ in true },
                                     sendUndo: { _, _ in true })

        XCTAssertEqual(store.availability, .disconnected)
        XCTAssertEqual(store.disabledReason, "Not connected to nostromd")
    }

    func testCommitWhileDisconnectedDoesNothingAndKeepsNothingForLater() {
        let rig = Rig(.disconnected)

        XCTAssertEqual(rig.commit(), .disconnected)
        rig.store.setAvailability(.ready)
        rig.time.advance(60)

        XCTAssertTrue(rig.archives.isEmpty)
        XCTAssertFalse(rig.store.wasArchived("m1"))
        XCTAssertNil(rig.store.toast)
        XCTAssertNil(rig.store.notice(for: "w1"))
        XCTAssertTrue(rig.announcements.isEmpty)
    }

    func testCommitWithoutConsentTellsTheCallerAndSendsNothing() {
        let rig = Rig(.needsConsent)

        XCTAssertEqual(rig.commit(), .needsConsent)

        XCTAssertTrue(rig.archives.isEmpty)
        XCTAssertFalse(rig.store.wasArchived("m1"))
        XCTAssertNil(rig.store.toast)
    }

    func testDisabledReasonFollowsAvailability() {
        let rig = Rig(.needsConsent)
        XCTAssertEqual(rig.store.disabledReason, "Needs permission to change your mailbox")

        rig.store.setAvailability(.ready)
        XCTAssertNil(rig.store.disabledReason)

        rig.store.setAvailability(.disconnected)
        XCTAssertEqual(rig.store.disabledReason, "Not connected to nostromd")
    }

    func testASecondCommitOfAPendingOrArchivedMessageIsSilentlyIgnored() {
        let rig = Rig()
        rig.commit()

        XCTAssertEqual(rig.commit(window: "w2"), .alreadyArchived)
        rig.answer(.ok)
        XCTAssertEqual(rig.commit(window: "w2"), .alreadyArchived)

        XCTAssertEqual(rig.archives.count, 1)
        XCTAssertNil(rig.store.notice(for: "w2"))
        XCTAssertEqual(rig.store.toast?.windowId, "w1")
        XCTAssertEqual(rig.announcements.count, 1)
    }

    func testAnArchiveThatCannotBeSentLeavesNoTrace() {
        let rig = Rig()
        rig.archiveSendSucceeds = false

        XCTAssertEqual(rig.commit(), .notSent)

        XCTAssertFalse(rig.store.wasArchived("m1"))
        XCTAssertNil(rig.store.toast)
        XCTAssertTrue(rig.announcements.isEmpty)

        rig.archiveSendSucceeds = true
        XCTAssertEqual(rig.commit(), .sent, "the message can be archived again")
    }

    // MARK: - Toast

    func testCommitShowsAToastInTheOriginatingWindowForFiveSeconds() {
        let rig = Rig()
        rig.commit(subject: "Lunch", window: "w2")

        XCTAssertEqual(rig.store.toast?.windowId, "w2")
        XCTAssertEqual(rig.store.toast?.messageId, "m1")
        XCTAssertEqual(rig.store.toast?.text, "Archived \"Lunch\"")
        XCTAssertEqual(rig.store.toast?.buttonTitle, "Undo")
        XCTAssertTrue(rig.store.wasArchived("m1"))

        rig.time.advance(4.9)
        XCTAssertNotNil(rig.store.toast)
        rig.time.advance(0.1)
        XCTAssertNil(rig.store.toast)
        XCTAssertTrue(rig.store.wasArchived("m1"))
    }

    func testTheFiveSecondsRunFromTheCommitNotFromTheAnswer() {
        let rig = Rig()
        rig.commit()
        rig.time.advance(4)
        rig.answer(.ok)

        rig.time.advance(1)

        XCTAssertNil(rig.store.toast)
    }

    func testTheToastTruncatesSubjectsLongerThanFortyCharacters() {
        let forty = String(repeating: "a", count: 40)
        let rig = Rig()

        rig.commit("m1", subject: forty)
        XCTAssertEqual(rig.store.toast?.text, "Archived \"\(forty)\"")

        rig.commit("m2", subject: forty + "b")
        XCTAssertEqual(rig.store.toast?.text, "Archived \"\(forty)…\"")
    }

    func testANewerCommitReplacesTheToastAndRestartsItsFiveSeconds() {
        let rig = Rig()
        rig.commit("m1", window: "w1")
        rig.time.advance(3)
        rig.commit("m2", window: "w2")

        rig.time.advance(3)

        XCTAssertEqual(rig.store.toast?.messageId, "m2", "the first timer must not end the second toast")
        XCTAssertEqual(rig.store.toast?.windowId, "w2")
        XCTAssertTrue(rig.store.wasArchived("m1"))
    }

    func testTheStorePublishesWhenTheToastAppearsAndExpires() {
        let rig = Rig()
        var changes = 0
        let subscription = rig.store.objectWillChange.sink { changes += 1 }

        rig.commit()
        XCTAssertGreaterThan(changes, 0)
        let afterCommit = changes
        rig.time.advance(5)
        XCTAssertGreaterThan(changes, afterCommit)
        subscription.cancel()
    }

    // MARK: - Undo

    func testUndoBeforeTheArchiveIsAnsweredSendsItAndEndsTheToast() {
        let rig = Rig()
        rig.commit()

        XCTAssertTrue(rig.store.undo())

        XCTAssertEqual(rig.undos, [Rig.Undo(requestId: rig.archives[0].requestId, messageId: "m1")])
        XCTAssertNil(rig.store.toast)
        XCTAssertTrue(rig.store.isMovingBack("m1"))
        XCTAssertTrue(rig.store.wasArchived("m1"))
        XCTAssertFalse(rig.store.undo(), "there is nothing left to undo")
        XCTAssertEqual(rig.undos.count, 1)
    }

    func testUndoOnlyReachesTheNewestArchive() {
        let rig = Rig()
        rig.commit("m1")
        rig.commit("m2")

        XCTAssertTrue(rig.store.undo())
        XCTAssertFalse(rig.store.undo(), "the older archive's undo ended when it was replaced")

        XCTAssertEqual(rig.undos.map(\.messageId), ["m2"])
    }

    func testUndoAfterFiveSecondsSendsNothing() {
        let rig = Rig()
        rig.commit()
        rig.time.advance(5)

        XCTAssertFalse(rig.store.undo())

        XCTAssertTrue(rig.undos.isEmpty)
    }

    func testUndoAfterFiveSecondsSendsNothingEvenIfTheTimerIsLate() {
        let rig = Rig()
        rig.commit()
        rig.time.advanceClockOnly(5.1)

        XCTAssertFalse(rig.store.undo())

        XCTAssertTrue(rig.undos.isEmpty)
    }

    func testAnUndoThatCannotBeSentChangesNothing() {
        let rig = Rig()
        rig.commit()
        let toast = rig.store.toast
        rig.undoSendSucceeds = false

        XCTAssertFalse(rig.store.undo())

        XCTAssertEqual(rig.store.toast, toast)
        XCTAssertFalse(rig.store.isMovingBack("m1"))
        XCTAssertTrue(rig.store.wasArchived("m1"))
    }

    func testAConfirmedUndoMakesTheMessageArchivableAgain() {
        let rig = Rig()
        rig.commit(window: "w2")
        rig.answer(.ok)
        rig.store.undo()

        rig.answerUndo(.movingBack)
        XCTAssertTrue(rig.store.isMovingBack("m1"))
        XCTAssertTrue(rig.store.wasArchived("m1"))

        rig.answerUndo(.ok)

        XCTAssertFalse(rig.store.isMovingBack("m1"))
        XCTAssertFalse(rig.store.wasArchived("m1"))
        XCTAssertNil(rig.store.notice(for: "w2"))
        XCTAssertEqual(rig.announcements.last, Rig.Announcement(text: "Moved back to Inbox.", windowId: "w2"))
        XCTAssertEqual(rig.commit(), .sent)
    }

    func testUndoFindingTheMessageGoneSaysSoInTheOriginatingWindow() {
        let rig = Rig()
        rig.commit(window: "w2")
        rig.store.undo()

        rig.answerUndo(.gone)

        XCTAssertEqual(rig.store.notice(for: "w2")?.text, undoGoneText)
        XCTAssertNil(rig.store.notice(for: "w2")?.action)
        XCTAssertFalse(rig.store.isMovingBack("m1"))
        XCTAssertFalse(rig.store.wasArchived("m1"))
        XCTAssertEqual(rig.announcements.last, Rig.Announcement(text: undoGoneText, windowId: "w2"))
    }

    func testAnUndoThatGivesUpLeavesTheMessageArchivedAndOffersOutlook() {
        let rig = Rig()
        rig.commit(window: "w2")
        rig.store.undo()

        rig.answerUndo(.gaveUp)

        XCTAssertEqual(rig.store.notice(for: "w2")?.text, undoGaveUpText)
        XCTAssertEqual(rig.store.notice(for: "w2")?.action, .openInOutlook)
        XCTAssertFalse(rig.store.isMovingBack("m1"))
        XCTAssertTrue(rig.store.wasArchived("m1"))
        XCTAssertEqual(rig.commit(), .alreadyArchived)
        XCTAssertEqual(rig.announcements.last, Rig.Announcement(text: undoGaveUpText, windowId: "w2"))
    }

    func testAnUndoThatCannotBeConfirmedSaysToCheckBothFoldersAndLetsTheMessageBeArchivedAgain() {
        let rig = Rig()
        let link = "https://outlook.office.com/m/1"
        XCTAssertEqual(rig.store.commit(FredArchiveMessage(id: "m1", subject: "Lunch", webLink: link),
                                        origin: .swipe, windowId: "w2"), .sent)
        let original = rig.archives[0].requestId
        rig.store.undo()

        rig.answerUndo(.unconfirmed)

        let notice = rig.store.notice(for: "w2")
        XCTAssertEqual(notice?.text, undoUnconfirmedText)
        XCTAssertEqual(notice?.action, .openInOutlook)
        XCTAssertEqual(notice?.webLink, link)
        XCTAssertNil(rig.store.notice(for: "w1"))
        XCTAssertFalse(rig.store.isMovingBack("m1"))
        XCTAssertFalse(rig.store.wasArchived("m1"))
        XCTAssertEqual(rig.announcements.last, Rig.Announcement(text: undoUnconfirmedText, windowId: "w2"))

        XCTAssertEqual(rig.commit(window: "w2"), .sent)
        let toast = rig.store.toast
        let announcements = rig.announcements

        rig.store.archiveOutcome(requestId: original, .ok)

        XCTAssertEqual(rig.store.toast, toast)
        XCTAssertNil(rig.store.notice(for: "w2"))
        XCTAssertEqual(rig.announcements, announcements)
        XCTAssertTrue(rig.store.wasArchived("m1"))
        XCTAssertFalse(rig.store.isMovingBack("m1"))
        rig.answer(.server)
        XCTAssertEqual(rig.store.notice(for: "w2")?.text, serverText,
                       "the new archive was still waiting for its own answer")
    }

    // MARK: - Failures and notices

    func testEveryArchiveFailureReplacesTheToastWithItsNotice() {
        for outcome in FredArchiveOutcome.allCases {
            let expected: (text: String, action: FredArchiveNoticeAction?)
            switch outcome {
            case .ok: continue
            case .permission: expected = (permissionText, .grantPermission)
            case .gone: expected = (goneText, nil)
            case .throttled: expected = (throttledText, nil)
            case .server: expected = (serverText, nil)
            case .network: expected = (networkText, nil)
            case .signInExpired: expected = (signInText, .signIn)
            }
            let rig = Rig()
            rig.commit(window: "w2")

            rig.answer(outcome)

            let notice = rig.store.notice(for: "w2")
            XCTAssertEqual(notice?.text, expected.text, "\(outcome)")
            XCTAssertEqual(notice?.action, expected.action, "\(outcome)")
            XCTAssertEqual(notice?.messageId, "m1", "\(outcome)")
            XCTAssertEqual(notice?.windowId, "w2", "\(outcome)")
            XCTAssertNil(rig.store.notice(for: "w1"), "\(outcome)")
            XCTAssertNil(rig.store.toast, "\(outcome)")
            XCTAssertFalse(rig.store.wasArchived("m1"), "\(outcome)")
            XCTAssertEqual(rig.announcements.last, Rig.Announcement(text: expected.text, windowId: "w2"), "\(outcome)")
            XCTAssertTrue(rig.lost.isEmpty, "\(outcome)")
        }
    }

    func testAFailureNoticeLastsEightSeconds() {
        let rig = Rig()
        rig.commit()
        rig.answer(.server)

        rig.time.advance(7.9)
        XCTAssertNotNil(rig.store.notice(for: "w1"))
        rig.time.advance(0.1)
        XCTAssertNil(rig.store.notice(for: "w1"))
    }

    func testTheNextArchiveClearsEveryNotice() {
        let rig = Rig()
        rig.commit("m1", window: "w1")
        rig.commit("m2", window: "w2")
        rig.answer("m1", .server)
        rig.answer("m2", .network)
        XCTAssertEqual(rig.store.notice(for: "w1")?.text, serverText)
        XCTAssertEqual(rig.store.notice(for: "w2")?.text, networkText)

        rig.commit("m3", window: "w3")

        XCTAssertNil(rig.store.notice(for: "w1"))
        XCTAssertNil(rig.store.notice(for: "w2"))
    }

    func testAnOlderArchiveFailingLeavesTheNewerToastAndItsUndo() {
        let rig = Rig()
        rig.commit("m1", window: "w1")
        rig.commit("m2", window: "w2")

        rig.answer("m1", .gone)

        XCTAssertEqual(rig.store.notice(for: "w1")?.text, goneText)
        XCTAssertEqual(rig.store.toast?.messageId, "m2")
        XCTAssertTrue(rig.store.undo())
        XCTAssertEqual(rig.undos.map(\.messageId), ["m2"])
    }

    func testOutcomesForUnknownRequestsAreIgnored() {
        let rig = Rig()
        rig.commit()
        let toast = rig.store.toast

        rig.store.archiveOutcome(requestId: "nobody", .server)
        rig.store.undoOutcome(requestId: "nobody", .gaveUp)

        XCTAssertEqual(rig.store.toast, toast)
        XCTAssertNil(rig.store.notice(for: "w1"))
        XCTAssertTrue(rig.store.wasArchived("m1"))
        XCTAssertEqual(rig.announcements.count, 1)
    }

    // MARK: - Disconnect

    func testDisconnectReportsEveryUnansweredArchiveAsLost() {
        let rig = Rig()
        rig.commit("m1", window: "w1")
        rig.commit("m2", window: "w2")

        rig.store.setAvailability(.disconnected)

        XCTAssertEqual(rig.lost.sorted(), ["m1", "m2"])
        for (window, message) in [("w1", "m1"), ("w2", "m2")] {
            XCTAssertEqual(rig.store.notice(for: window)?.text, lostText)
            XCTAssertEqual(rig.store.notice(for: window)?.messageId, message)
            XCTAssertNil(rig.store.notice(for: window)?.action)
            XCTAssertFalse(rig.store.wasArchived(message))
            XCTAssertTrue(rig.announcements.contains(.init(text: lostText, windowId: window)))
        }
        XCTAssertNil(rig.store.toast)
        XCTAssertFalse(rig.store.undo())

        rig.store.setAvailability(.ready)
        XCTAssertEqual(rig.archives.count, 2, "nothing is resent on reconnect")
    }

    func testDisconnectLeavesConfirmedArchivesArchived() {
        let rig = Rig()
        rig.commit()
        rig.answer(.ok)

        rig.store.setAvailability(.disconnected)

        XCTAssertTrue(rig.lost.isEmpty)
        XCTAssertNil(rig.store.notice(for: "w1"))
        XCTAssertTrue(rig.store.wasArchived("m1"))
    }

    func testDisconnectStopsShowingAConfirmedArchiveAsMovingBack() {
        let rig = Rig()
        rig.commit()
        rig.answer(.ok)
        rig.store.undo()

        rig.store.setAvailability(.disconnected)

        XCTAssertFalse(rig.store.isMovingBack("m1"))
        XCTAssertFalse(rig.store.wasArchived("m1"))
        XCTAssertNil(rig.store.notice(for: "w1"))
        XCTAssertTrue(rig.lost.isEmpty)
    }

    // MARK: - Announcements

    func testCommitAnnouncesTheFullSubjectAndTheUndoShortcutToItsWindow() {
        let subject = String(repeating: "long subject ", count: 6)
        let rig = Rig()

        rig.commit(subject: subject, window: "w2")

        XCTAssertEqual(rig.announcements, [
            .init(text: "Archived \(subject). Press Command Z within 5 seconds to undo.", windowId: "w2")
        ])
        rig.answer(.ok)
        XCTAssertEqual(rig.announcements.count, 1, "a successful answer says nothing more")
    }
}
