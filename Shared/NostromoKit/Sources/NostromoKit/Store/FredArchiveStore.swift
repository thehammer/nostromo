// FredArchiveStore.swift
//
// The Mac side of archiving mail from Fred: which messages this app archived, the
// one live undo toast, the per-window failure notices and the announcements. No
// AppKit and no socket code: the app feeds in availability and outcomes and
// supplies the two senders. One instance is shared by all windows.
//
// Subjects are mail content: never log one.

import Combine
import Foundation

// MARK: - Inputs

/// What the store needs to know about a message (the app has its own mail item type).
public struct FredArchiveMessage: Equatable {
    public let id: String
    public let subject: String
    /// The message's web link, kept so a later notice can open it after its row is gone.
    public let webLink: String?

    public init(id: String, subject: String, webLink: String? = nil) {
        self.id = id
        self.subject = subject
        self.webLink = webLink
    }
}

public enum FredArchiveOrigin {
    case swipe, menu, keyboard, detail, accessibility
}

public enum FredArchiveStoreAvailability {
    case ready, needsConsent, disconnected
}

public enum FredArchiveOutcome: CaseIterable {
    case ok, permission, gone, throttled, server, network, signInExpired
}

public enum FredUndoOutcome {
    case ok, movingBack, gone, gaveUp, unconfirmed
}

// MARK: - Outputs

public enum FredArchiveCommitResult: Equatable {
    case sent, needsConsent, disconnected, alreadyArchived, notSent
}

public struct FredArchiveToast: Equatable {
    public let windowId: String
    public let messageId: String
    public let text: String
    public let buttonTitle: String
}

public enum FredArchiveNoticeAction: Equatable {
    case grantPermission, signIn, openInOutlook
}

public struct FredArchiveNotice: Equatable {
    public let windowId: String
    public let messageId: String
    public let text: String
    public let action: FredArchiveNoticeAction?
    /// The archived message's web link (unvalidated), for `.openInOutlook`.
    public internal(set) var webLink: String? = nil
}

public enum FredArchiveWording {
    public static let undoButton = "Undo"
    public static let grantPermissionButton = "Grant permission…"
    public static let signInButton = "Sign in again…"
    public static let openInOutlookButton = "Open in Outlook"
    public static let permission = "Archive needs permission to change your mailbox. Grant permission…"
    public static let gone = "This message was already moved or deleted in another app."
    public static let throttled = "Outlook is busy. Try again in a minute."
    public static let server = "Outlook couldn't archive this right now. Try again."
    public static let network = "Couldn't reach Outlook. The message is still in your Inbox."
    public static let signInExpired = "Fred's Microsoft sign-in has expired. Sign in again…"
    public static let lostConnection = "Lost connection to nostromd before the archive was confirmed. "
        + "The Inbox will show the real state when it reconnects."
    public static let undoGone = "Couldn't move it back: the message was moved or deleted in another app."
    public static let undoGaveUp = "Couldn't move it back to your Inbox. It's in your Archive folder."
    public static let undoUnconfirmed = "Couldn't confirm the move back. Check your Inbox and your Archive folder."
    public static let movingBack = "Moving back…"
    public static let disabledDisconnected = "Not connected to nostromd"
    public static let disabledNeedsConsent = "Needs permission to change your mailbox"
    public static let movedBackAnnouncement = "Moved back to Inbox."

    private static let toastSubjectLimit = 40

    public static func toast(subject: String) -> String {
        let shown = subject.count > toastSubjectLimit
            ? subject.prefix(toastSubjectLimit) + "…"
            : subject[...]
        return "Archived \"\(shown)\""
    }

    public static func archivedAnnouncement(subject: String) -> String {
        "Archived \(subject). Press Command Z within 5 seconds to undo."
    }
}

// MARK: - Store

@MainActor
public final class FredArchiveStore: ObservableObject {
    public typealias Scheduler = (TimeInterval, @escaping @MainActor () -> Void) -> AnyCancellable

    private static let undoWindow: TimeInterval = 5
    private static let noticeDuration: TimeInterval = 8

    /// One archive this app sent. Kept while the message counts as archived here.
    private struct Record {
        let requestId: String
        let windowId: String
        let webLink: String?
        var answered = false
        var movingBack = false
    }

    /// The archive that can still be undone.
    private struct Undoable {
        let messageId: String
        let deadline: Date
    }

    public private(set) var availability: FredArchiveStoreAvailability = .disconnected
    public var onAnnouncement: ((_ text: String, _ windowId: String) -> Void)?
    /// An unanswered archive was lost to a disconnect: put its row back.
    public var onLost: ((_ messageId: String) -> Void)?

    @Published public private(set) var toast: FredArchiveToast?
    @Published private var notices: [String: FredArchiveNotice] = [:]
    @Published private var records: [String: Record] = [:]  // by message id

    private var undoable: Undoable?
    private var toastJob: AnyCancellable?
    private var noticeJobs: [String: AnyCancellable] = [:]

    private let clock: () -> Date
    private let after: Scheduler
    private let sendArchive: (String, String, FredArchiveOrigin, Date) -> Bool
    private let sendUndo: (String, String) -> Bool

    public init(clock: @escaping () -> Date,
                after: @escaping Scheduler,
                sendArchive: @escaping (_ requestId: String, _ messageId: String,
                                        _ origin: FredArchiveOrigin, _ committedAt: Date) -> Bool,
                sendUndo: @escaping (_ requestId: String, _ messageId: String) -> Bool) {
        self.clock = clock
        self.after = after
        self.sendArchive = sendArchive
        self.sendUndo = sendUndo
    }

    // MARK: Queries

    public func notice(for windowId: String) -> FredArchiveNotice? { notices[windowId] }

    public func wasArchived(_ messageId: String) -> Bool { records[messageId] != nil }

    /// The window that archived `messageId`, while it counts as archived here.
    public func archivingWindow(of messageId: String) -> String? { records[messageId]?.windowId }

    public func isMovingBack(_ messageId: String) -> Bool { records[messageId]?.movingBack ?? false }

    public var disabledReason: String? {
        switch availability {
        case .ready: return nil
        case .needsConsent: return FredArchiveWording.disabledNeedsConsent
        case .disconnected: return FredArchiveWording.disabledDisconnected
        }
    }

    // MARK: Actions

    public func setAvailability(_ new: FredArchiveStoreAvailability) {
        guard new != availability else { return }
        objectWillChange.send()
        availability = new
        if new == .disconnected { handleDisconnect() }
    }

    public func commit(_ message: FredArchiveMessage,
                       origin: FredArchiveOrigin,
                       windowId: String) -> FredArchiveCommitResult {
        guard records[message.id] == nil else { return .alreadyArchived }
        switch availability {
        case .disconnected: return .disconnected
        case .needsConsent: return .needsConsent
        case .ready: break
        }

        let requestId = UUID().uuidString
        let now = clock()
        guard sendArchive(requestId, message.id, origin, now) else { return .notSent }

        records[message.id] = Record(requestId: requestId, windowId: windowId, webLink: message.webLink)
        clearNotices()
        endToast()
        undoable = Undoable(messageId: message.id, deadline: now.addingTimeInterval(Self.undoWindow))
        toast = FredArchiveToast(windowId: windowId,
                                 messageId: message.id,
                                 text: FredArchiveWording.toast(subject: message.subject),
                                 buttonTitle: FredArchiveWording.undoButton)
        toastJob = after(Self.undoWindow) { [weak self] in self?.endToast() }
        onAnnouncement?(FredArchiveWording.archivedAnnouncement(subject: message.subject), windowId)
        return .sent
    }

    /// Undoes the newest archive while its toast is live, answered or not.
    @discardableResult
    public func undo() -> Bool {
        // The deadline is checked too: the expiry timer can fire late.
        guard let undoable, clock() < undoable.deadline,
              let record = records[undoable.messageId],
              sendUndo(record.requestId, undoable.messageId) else { return false }
        records[undoable.messageId]?.movingBack = true
        endToast()
        return true
    }

    // MARK: Outcomes

    public func archiveOutcome(requestId: String, _ outcome: FredArchiveOutcome) {
        guard let (messageId, record) = find(requestId), !record.answered else { return }

        let text: String
        var action: FredArchiveNoticeAction?
        switch outcome {
        case .ok:
            records[messageId]?.answered = true
            return
        case .permission:
            text = FredArchiveWording.permission
            action = .grantPermission
        case .gone: text = FredArchiveWording.gone
        case .throttled: text = FredArchiveWording.throttled
        case .server: text = FredArchiveWording.server
        case .network: text = FredArchiveWording.network
        case .signInExpired:
            text = FredArchiveWording.signInExpired
            action = .signIn
        }
        forget(messageId)
        show(FredArchiveNotice(windowId: record.windowId, messageId: messageId, text: text, action: action))
    }

    public func undoOutcome(requestId: String, _ outcome: FredUndoOutcome) {
        guard let (messageId, record) = find(requestId), record.movingBack else { return }

        switch outcome {
        case .movingBack:
            break
        case .ok:
            forget(messageId)
            onAnnouncement?(FredArchiveWording.movedBackAnnouncement, record.windowId)
        case .gone:
            forget(messageId)
            show(FredArchiveNotice(windowId: record.windowId, messageId: messageId,
                                   text: FredArchiveWording.undoGone, action: nil))
        case .unconfirmed:
            // Nobody knows where it is, so it no longer counts as archived and can be archived again.
            forget(messageId)
            show(FredArchiveNotice(windowId: record.windowId, messageId: messageId,
                                   text: FredArchiveWording.undoUnconfirmed, action: .openInOutlook,
                                   webLink: record.webLink))
        case .gaveUp:
            records[messageId]?.movingBack = false
            show(FredArchiveNotice(windowId: record.windowId, messageId: messageId,
                                   text: FredArchiveWording.undoGaveUp, action: .openInOutlook,
                                   webLink: record.webLink))
        }
    }

    // MARK: Internals

    private func find(_ requestId: String) -> (String, Record)? {
        records.first { $0.value.requestId == requestId }.map { ($0.key, $0.value) }
    }

    /// The message no longer counts as archived here, so it has nothing left to undo.
    private func forget(_ messageId: String) {
        records[messageId] = nil
        if undoable?.messageId == messageId { endToast() }
    }

    private func endToast() {
        toastJob = nil
        undoable = nil
        toast = nil
    }

    private func show(_ notice: FredArchiveNotice) {
        let windowId = notice.windowId
        notices[windowId] = notice
        noticeJobs[windowId] = after(Self.noticeDuration) { [weak self] in
            self?.notices[windowId] = nil
            self?.noticeJobs[windowId] = nil
        }
        onAnnouncement?(notice.text, windowId)
    }

    private func clearNotices() {
        noticeJobs = [:]
        notices = [:]
    }

    private func handleDisconnect() {
        for (messageId, record) in records {
            if !record.answered {
                forget(messageId)
                show(FredArchiveNotice(windowId: record.windowId, messageId: messageId,
                                       text: FredArchiveWording.lostConnection, action: nil))
                onLost?(messageId)
            } else if record.movingBack {
                // No undo answer is coming: drop it rather than show "Moving back…" forever.
                forget(messageId)
            }
        }
    }
}
