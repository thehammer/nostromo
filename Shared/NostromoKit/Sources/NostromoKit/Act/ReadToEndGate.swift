// NostromoKit — ReadToEndGate.swift
//
// "Allow stays disabled until the whole text has been on screen": the only thing between a long
// command and a thumb. Pure state, keyed by the card's LOCAL digest, so a changed card (a new
// digest) starts unread, and a visibility event that belongs to an old card is ignored. Layout
// changes (Dynamic Type, rotation) never un-read a card: nothing here ever goes from read back to
// unread except a new digest.
//
// Allow also waits for a PAUSE: the end of the text must have been visible for `readFor`
// continuously (the Mac card's guard), so a tap that lands the moment a card appears goes nowhere.
// The clock is passed in. If the end leaves the screen before the second is up the second starts again.
//
// Two ways to learn the end was reached:
//   * the end sentinel in the card's scroll view became visible (or VoiceOver focused the last line);
//   * the fallback: when no geometry event arrived within `fallbackAfter` of the card appearing,
//     the end cannot be observed, so the card offers a paged reader and the last page counts.

import Foundation

public struct ReadToEndGate: Equatable {

    /// How long a card waits for the first geometry event before the paged reader is offered.
    public static let fallbackAfter: Duration = .seconds(1)

    /// How the end of the text is shown.
    public enum Mode: Equatable {
        /// The text scrolls and the end sentinel is observed.
        case scroll
        /// The end cannot be observed: a full-screen reader pages the text.
        case paged
    }

    /// How long the end of the text must stay visible before Allow is enabled.
    public static let readFor: Duration = .seconds(1)

    private var digest: String?
    private var read = false
    private var endVisibleSince: ContinuousClock.Instant?
    private var geometrySeen = false
    private var appearedAt: ContinuousClock.Instant?

    public init() {}

    /// The card with `digest` is on screen (at `now`). A different digest than before resets
    /// everything; the same digest changes nothing.
    public mutating func cardAppeared(digest: String, at now: ContinuousClock.Instant) {
        guard digest != self.digest else { return }
        self.digest = digest
        read = false
        endVisibleSince = nil
        geometrySeen = false
        appearedAt = now
    }

    /// The chat showing this card came back after it was hidden or covered: the one-second tap guard
    /// starts again for the CURRENT digest. A read card stays read and a started second is untouched
    /// (the card calls `visibilityInterrupted` when the area goes away). A different digest does nothing.
    public mutating func cardReappeared(digest: String, at now: ContinuousClock.Instant) {
        guard digest == self.digest else { return }
        appearedAt = now
    }

    /// The scroll view reported its geometry (whether or not the end is visible yet): the end can be observed.
    public mutating func geometryReported(digest: String) {
        guard digest == self.digest else { return }
        geometrySeen = true
    }

    /// The end of the text is on screen (at `now`). An event for any digest but the current one is
    /// ignored. Repeating it keeps the first moment.
    public mutating func endBecameVisible(digest: String, at now: ContinuousClock.Instant) {
        guard digest == self.digest else { return }
        geometrySeen = true
        if endVisibleSince == nil { endVisibleSince = now }
    }

    /// The end of the text is not on screen any more (at `now`). A second that was already up still
    /// counts (the card stays read); one that was not up starts again.
    public mutating func endLeftScreen(digest: String, at now: ContinuousClock.Instant) {
        guard digest == self.digest else { return }
        if let since = endVisibleSince, now - since >= Self.readFor { read = true }
        endVisibleSince = nil
    }

    /// The card can no longer be seen (the app left the foreground, the card's view went away): a
    /// second that was not yet up is dropped, so after the return Allow needs a full fresh second
    /// of the end being visible. A second already up still counts, as in `endLeftScreen`.
    public mutating func visibilityInterrupted(at now: ContinuousClock.Instant) {
        if let digest { endLeftScreen(digest: digest, at: now) }
    }

    /// The last page of the paged reader was shown (at `now`).
    public mutating func lastPageShown(digest: String, at now: ContinuousClock.Instant) {
        endBecameVisible(digest: digest, at: now)
    }

    /// Whether the end of the card with `digest` has been on screen for `readFor`. What enables
    /// Allow. Once true it stays true until a new digest.
    public func isRead(digest: String, at now: ContinuousClock.Instant) -> Bool {
        guard digest == self.digest else { return false }
        if read { return true }
        guard let since = endVisibleSince else { return false }
        return now - since >= Self.readFor
    }

    /// Whether the card with `digest` has been on screen for `readFor` (since `cardAppeared`). The tap
    /// guard of a card that has just become current: a tap that was aimed at the previous card's
    /// Allow or Deny position lands on nothing until this is true, even when the end was already visible.
    public func hasBeenShownLongEnough(digest: String, at now: ContinuousClock.Instant) -> Bool {
        guard digest == self.digest, let appearedAt else { return false }
        return now - appearedAt >= Self.readFor
    }

    /// Which way the end is shown at `now`: the paged reader once a card has waited `fallbackAfter`
    /// with no geometry event, the scroll view otherwise.
    public func mode(digest: String, at now: ContinuousClock.Instant) -> Mode {
        guard digest == self.digest, !read, endVisibleSince == nil, !geometrySeen, let appearedAt else { return .scroll }
        return now - appearedAt >= Self.fallbackAfter ? .paged : .scroll
    }
}
