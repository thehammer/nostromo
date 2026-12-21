#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — ScreenshotOffer.swift
//
// The offer the app makes when the operator takes an iOS screenshot while Nostromo is in front
// (phone-send-screen, part 3): "Send this screen to a session?". A small state machine over ONE
// picture held in memory, and the store a view watches.
//
//   idle -> offered(picture, at) -> choosing(picture) -> handedOff(host, tag)
//                              \\-> dismissed
//
// A new screenshot while offered (or choosing) replaces the picture. The offer lapses by itself after
// `lifetime` (10 s) unless he is choosing. The picture is dropped, not just hidden, on dismiss, on
// timeout, on the app going to the background and on hand-off: after a hand-off it lives only until it
// reaches the chat's tray (`deliver`), a few seconds at most while the chat opens. Nothing here sends
// anything: the picture waits in the chat's tray for the operator's own Send.
//
// Pure: no UIKit, no disk, no pasteboard, no log.

import Foundation

public struct ScreenshotOffer {
    /// How long the banner stays when he does nothing.
    public static let lifetime: TimeInterval = 10

    public enum State {
        case idle
        case offered(PreparedImage, at: Date)
        case choosing(PreparedImage)
        case handedOff(host: String, tag: String)
        case dismissed
    }

    public private(set) var state: State = .idle

    public init() {}

    /// The picture on offer (in the banner or the sheet), nil in every other state.
    public var picture: PreparedImage? {
        switch state {
        case .offered(let picture, _), .choosing(let picture): return picture
        case .idle, .handedOff, .dismissed: return nil
        }
    }

    public var isOffered: Bool {
        if case .offered = state { return true }
        return false
    }

    public var isChoosing: Bool {
        if case .choosing = state { return true }
        return false
    }

    /// A screenshot was taken and its picture prepared: it replaces any picture on offer.
    public mutating func screenshotTaken(_ picture: PreparedImage, at now: Date) {
        state = .offered(picture, at: now)
    }

    /// He tapped Choose…: the timer stops mattering. Only an offer can be chosen from.
    public mutating func choose() {
        guard case .offered(let picture, _) = state else { return }
        state = .choosing(picture)
    }

    /// Dismiss in the banner, Cancel in the sheet.
    public mutating func dismiss() {
        guard picture != nil else { return }
        state = .dismissed
    }

    /// Time has passed: an offer older than `lifetime` lapses. Choosing never does.
    public mutating func tick(now: Date) {
        guard case .offered(_, let at) = state, now.timeIntervalSince(at) >= Self.lifetime else { return }
        state = .dismissed
    }

    /// The app left the foreground: nothing on offer survives it.
    public mutating func backgrounded() {
        guard picture != nil else { return }
        state = .dismissed
    }

    /// He chose a session: the picture leaves the offer (returned to the caller, who owns it now).
    public mutating func handOff(host: String, tag: String) -> PreparedImage? {
        guard case .choosing(let picture) = state else { return nil }
        state = .handedOff(host: host, tag: tag)
        return picture
    }
}

/// What a view watches: the offer, its 10-second timer, and the picture on its way to a chat's tray.
@MainActor
public final class ScreenshotOfferStore: ObservableObject {
    /// How long a hand-off waits for the chat to be ready to take the picture.
    public static let deliveryPatience: TimeInterval = 8
    /// How long a chat that is current and still lists no picture feature for its host is given to hear
    /// the host's gate before the host is taken to be too old (the gate follows the chat's snapshot).
    public static let hostGateGrace: TimeInterval = 2

    /// Runs `work` after `seconds` on the main actor; returns what cancels it. Replaced in tests.
    public typealias Scheduler = (TimeInterval, @escaping @MainActor () -> Void) -> () -> Void

    @Published public private(set) var offer = ScreenshotOffer()
    /// Asks every host for its session list now (the chooser opening, the banner appearing). Set by the app.
    public var refreshLists: () -> Void = {}
    /// The chat that was on screen when the screenshot was taken: memory only, never kept past the picture.
    public var shownChat: SendTarget? { offer.picture == nil ? nil : shownChatAtCapture }
    private var shownChatAtCapture: SendTarget?
    /// A word about a picture that could not be put in the chat's tray (shown once, dismissable).
    @Published public private(set) var notice: String?

    /// The picture between "Continue in chat" and the chat's tray, with where it is going.
    private var delivery: (picture: PreparedImage, target: SendTarget)?
    private let now: () -> Date
    private let schedule: Scheduler
    private var cancelExpiry: (() -> Void)?
    private var cancelPatience: (() -> Void)?
    /// When the chat first answered "the host takes no pictures" for the picture on its way.
    private var hostTooOldSince: Date?

    public init(now: @escaping () -> Date = Date.init,
                schedule: @escaping Scheduler = ScreenshotOfferStore.mainQueueScheduler) {
        self.now = now
        self.schedule = schedule
    }

    public nonisolated static let mainQueueScheduler: Scheduler = { seconds, work in
        let item = DispatchWorkItem { MainActor.assumeIsolated { work() } }
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: item)
        return { item.cancel() }
    }

    /// Where the picture on its way is going (the chat to watch), nil when none is.
    public var pendingTarget: SendTarget? { delivery?.target }

    /// Whether a banner is on screen: an offer, or the word about a picture that could not be added.
    public var bannerUp: Bool { offer.isOffered || notice != nil }

    /// A new screenshot's picture: it replaces any on offer and any still waiting for a chat.
    public func screenshotTaken(_ picture: PreparedImage, shownChat: SendTarget? = nil) {
        endDelivery()
        shownChatAtCapture = shownChat
        refreshLists()
        notice = nil
        offer.screenshotTaken(picture, at: now())
        cancelExpiry?()
        cancelExpiry = schedule(ScreenshotOffer.lifetime) { [weak self] in self?.expire() }
    }

    public func choose() {
        if offer.isOffered { refreshLists() }
        offer.choose()
        cancelExpiry?()
        cancelExpiry = nil
    }

    /// Cancel or swipe-down in the sheet, Dismiss in the banner. A picture already on its way to a chat
    /// (after Continue) is not his to drop here: SwiftUI may report the sheet closing as a dismissal, and
    /// that must not take the picture. It leaves by `deliver`, its patience, a new screenshot or backgrounding.
    public func dismiss() {
        guard delivery == nil else { return }
        offer.dismiss()
        cancelExpiry?()
        cancelExpiry = nil
        endDelivery()
        notice = nil
    }

    public func appBackgrounded() {
        offer.backgrounded()
        cancelExpiry?()
        cancelExpiry = nil
        endDelivery()
    }

    /// He picked a session and tapped Continue in chat. The picture now waits for that chat's tray.
    public func continueInChat(_ target: SendTarget) {
        guard let picture = offer.handOff(host: target.host, tag: target.tag) else { return }
        delivery = (picture, target)
        cancelPatience = schedule(Self.deliveryPatience) { [weak self] in self?.patienceRan() }
    }

    /// The chat of `pendingTarget` is open: puts the picture in its tray. `attach` is the chat's
    /// `HostedChatActions.attach`; `isReady` says whether it can take a picture yet (a chat just opened
    /// has not heard its host's gate). Returns true once the picture has left this store, whatever came
    /// of it; a refusal leaves `notice` for the operator.
    @discardableResult
    public func deliver(isReady: Bool, attach: (PreparedImage) -> HostedChatActions.AttachOutcome) -> Bool {
        guard let pending = delivery else { return false }
        if !isReady { return false }
        switch attach(pending.picture) {
        case .attached: notice = nil
        case .refused(let refusal): notice = ActCopy.text(for: refusal)
        case .unavailable(let why): notice = Self.notice(forUnavailable: why)
        }
        endDelivery()
        return true
    }

    /// `deliver(isReady:attach:)` for a chat that reports its `attachAvailability`: waits while the chat
    /// has not heard its host, and says at once (not after the 8 s patience) that a primary or host too
    /// old for pictures takes none. A host that lists no pictures is given `hostGateGrace` first, as a chat
    /// just opened answers the same way until its host's gate arrives.
    @discardableResult
    public func deliver(availability: HostedChatActions.AttachAvailability,
                        attach: (PreparedImage) -> HostedChatActions.AttachOutcome) -> Bool {
        guard delivery != nil else { return false }
        switch availability {
        case .primaryTooOld:
            return refuseDelivery(ActCopy.hostTakesNoPictures)
        case .hostTooOld:
            let since = hostTooOldSince ?? now()
            hostTooOldSince = since
            guard now().timeIntervalSince(since) >= Self.hostGateGrace else { return false }
            return refuseDelivery(ActCopy.hostTakesNoPictures)
        case .ok, .sendUnavailable:
            hostTooOldSince = nil
            return deliver(isReady: Self.chatCanAnswer(availability), attach: attach)
        }
    }

    public func clearNotice() { notice = nil }

    /// Whether a chat has heard enough to answer `attach`: a chat just opened is not current yet and
    /// has not heard its host's picture limits. Any other answer is final (the picture is attached, or
    /// refused with the tray's own words).
    public static func chatCanAnswer(_ availability: HostedChatActions.AttachAvailability) -> Bool {
        switch availability {
        case .sendUnavailable(.notCurrent), .hostTooOld: return false
        case .ok, .primaryTooOld, .sendUnavailable: return true
        }
    }

    private static func notice(forUnavailable why: HostedChatActions.AttachAvailability) -> String {
        switch why {
        case .primaryTooOld, .hostTooOld: return ActCopy.hostTakesNoPictures
        case .ok, .sendUnavailable: return ActCopy.pictureNotAdded
        }
    }

    private func refuseDelivery(_ words: String) -> Bool {
        notice = words
        endDelivery()
        return true
    }

    private func expire() {
        offer.tick(now: now())
        cancelExpiry = nil
    }

    private func patienceRan() {
        guard delivery != nil else { return }
        notice = ActCopy.pictureNotAdded
        endDelivery()
    }

    private func endDelivery() {
        delivery = nil
        hostTooOldSince = nil
        cancelPatience?()
        cancelPatience = nil
    }
}

/// The setting "Offer to send screenshots": on unless the operator turned it off.
public enum ScreenshotOfferSetting {
    public static let key = "nostromo.offerScreenshotSend"

    public static func isOn(_ defaults: UserDefaults) -> Bool {
        defaults.object(forKey: key) as? Bool ?? true
    }
}

/// The words of the screenshot offer, for the eye and for VoiceOver.
public enum ScreenshotOfferCopy {
    public static let question = "Send this screen to a session?"
    public static let announcement = "Screenshot taken. Send this screen to a session?"
    public static let choose = "Choose…"
    public static let dismiss = "Dismiss"
    public static let cancel = "Cancel"
    public static let sheetTitle = "Send this screen"
    public static let pictureLabel = "The screenshot of this screen"
    public static let continueInChat = "Continue in chat"
    public static let nothingSentYet = "Nothing is sent until you tap Send in the chat."
    public static let noSessions = "No session can take a picture right now."
    public static let lookingForSessions = "Looking for sessions…"
    public static let sendingLocked = "Unlock sending first."
    public static let noPersonalMac = "No personal Mac is connected."
    public static let primaryTakesNoPictures = "The primary does not take pictures yet."
    public static let settingTitle = "Offer to send screenshots"
    public static let settingFooter = "When you take a screenshot in Nostromo, offer to send that screen to a session."
}
#endif
