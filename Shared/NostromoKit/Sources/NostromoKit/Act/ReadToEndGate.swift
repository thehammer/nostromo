// NostromoKit — ReadToEndGate.swift
//
// "Allow stays disabled until the whole text has been on screen": the only thing between a long
// command and a thumb. Pure state, keyed by the card's LOCAL digest, so a changed card (a new
// digest) starts unread, and a visibility event that belongs to an old card is ignored. Layout
// changes (Dynamic Type, rotation) never un-read a card: nothing here ever goes from read back to
// unread except a new digest.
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

    private var digest: String?
    private var read = false
    private var geometrySeen = false
    private var appearedAt: ContinuousClock.Instant?

    public init() {}

    /// The card with `digest` is on screen (at `now`). A different digest than before resets
    /// everything; the same digest changes nothing.
    public mutating func cardAppeared(digest: String, at now: ContinuousClock.Instant) {
        guard digest != self.digest else { return }
        self.digest = digest
        read = false
        geometrySeen = false
        appearedAt = now
    }

    /// The scroll view reported its geometry (whether or not the end is visible yet): the end can be observed.
    public mutating func geometryReported(digest: String) {
        guard digest == self.digest else { return }
        geometrySeen = true
    }

    /// The end of the text was on screen. An event for any digest but the current one is ignored.
    public mutating func endBecameVisible(digest: String) {
        guard digest == self.digest else { return }
        geometrySeen = true
        read = true
    }

    /// The last page of the paged reader was shown.
    public mutating func lastPageShown(digest: String) {
        endBecameVisible(digest: digest)
    }

    /// Whether the end of the card with `digest` has been on screen. What enables Allow.
    public func isRead(digest: String) -> Bool {
        digest == self.digest && read
    }

    /// Which way the end is shown at `now`: the paged reader once a card has waited `fallbackAfter`
    /// with no geometry event, the scroll view otherwise.
    public func mode(digest: String, at now: ContinuousClock.Instant) -> Mode {
        guard digest == self.digest, !read, !geometrySeen, let appearedAt else { return .scroll }
        return now - appearedAt >= Self.fallbackAfter ? .paged : .scroll
    }
}
