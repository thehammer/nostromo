// NostromoKit — SessionActivityTracker.swift
//
// The phone's "this session has something new" state, per (host, tag).
//
// This is the phone's equivalent of the Mac's `FocusActivityCoordinator`, with the same rules and the
// same pure model (`FocusActivityModel.evaluate`):
//
//  * Each LIVE session list of a host is `ingest`ed: its counters replace that host's counters, and
//    each session is evaluated against what the phone last saw of it.
//  * A session counts as seen while a view reports `setLooking` at it (its conversation's end is on
//    screen). Marks catch up while seen, so what arrives while the operator looks never flags. When
//    he stops looking, the next list naming the session is also taken as seen (leave-pending): it
//    absorbs content that arrived while he was still looking.
//  * Epoch: a daemon restart (or a new Claude session id) starts a new `activity_epoch`. The model
//    then takes the new counters as the baseline, silently, exactly as on the Mac, so a restart
//    never lights up every session. A counter that went down re-baselines the same way.
//  * A host that sends no counters (a work satellite, an older daemon) shows nothing and saves nothing.
//
// Read state stays on the phone. Nothing here sends anything, and it knows no view framework.

import Foundation
import Combine
import CoreGraphics

@MainActor
public final class SessionActivityTracker {
    /// Fires only when some `state(for:)` changed.
    public let changes = PassthroughSubject<Void, Never>()
    /// A key became seen (ask for a fresh list, so the marks catch up on current counters).
    public var onBecameSeen: ((SessionKey) -> Void)?
    /// A key stopped being seen (ask for a fresh list).
    public var onStoppedBeingSeen: ((SessionKey) -> Void)?

    /// Every state that is not `.none`.
    public private(set) var states: [SessionKey: FocusActivityState] = [:]

    private let store: SessionSeenStore
    private var counters: [SessionKey: FocusActivityCounters] = [:]
    private var looking: [UUID: SessionKey] = [:]
    private var leavePending: Set<SessionKey> = []
    /// Consecutive live lists of its host a saved key has been missing from. Not persisted.
    private var missed: [SessionKey: Int] = [:]

    /// A saved mark is dropped only after the session was missing from this many consecutive live lists
    /// of its host, so one transient empty reply does not re-baseline everything.
    static let missesBeforePrune = 2

    public init(store: SessionSeenStore) {
        self.store = store
    }

    public func state(for key: SessionKey) -> FocusActivityState {
        states[key] ?? .none
    }

    /// One LIVE session list for one host. Other hosts are untouched.
    public func ingest(host: String, entries: [SessionActivityEntry]) {
        let seen = seenKeys
        for key in counters.keys where key.host == host { counters.removeValue(forKey: key) }
        var next = states.filter { $0.key.host != host }
        for entry in entries {
            let key = SessionKey(host: host, tag: entry.tag)
            if let activity = entry.activity { counters[key] = activity }
            let isSeen = seen.contains(key) || leavePending.contains(key)
            let state = evaluate(key, isSeen: isSeen)
            if state != .none { next[key] = state }
        }
        let listed = Set(entries.map(\.tag))
        var keep = listed
        for key in store.keys where key.host == host && !listed.contains(key.tag) {
            let count = (missed[key] ?? 0) + 1
            missed[key] = count
            if count < Self.missesBeforePrune { keep.insert(key.tag) } else { missed.removeValue(forKey: key) }
        }
        for tag in listed { missed.removeValue(forKey: SessionKey(host: host, tag: tag)) }
        store.prune(host: host, keeping: keep)
        leavePending = leavePending.filter { $0.host != host || !listed.contains($0.tag) }
        publish(next)
    }

    /// One on-screen view's report: it is looking at `key`, or at nothing (`nil`).
    public func setLooking(viewer: UUID, at key: SessionKey?) {
        let before = seenKeys
        if let key { looking[viewer] = key } else { looking.removeValue(forKey: viewer) }
        let after = seenKeys

        var next = states
        for key in after.subtracting(before) {
            leavePending.remove(key)
            apply(evaluate(key, isSeen: true), to: key, in: &next)
        }
        var stopped: [SessionKey] = []
        for key in before.subtracting(after) {
            apply(evaluate(key, isSeen: true), to: key, in: &next)
            leavePending.insert(key)
            stopped.append(key)
        }
        publish(next)
        for key in after.subtracting(before) { onBecameSeen?(key) }
        for key in stopped { onStoppedBeingSeen?(key) }
    }

    /// Forget everything: counters, states, viewers, leave-pending and the saved marks.
    public func wipe() {
        let hadStates = !states.isEmpty
        counters = [:]
        states = [:]
        looking = [:]
        leavePending = []
        missed = [:]
        store.removeAll()
        if hadStates { changes.send() }
    }

    // MARK: - Private

    private var seenKeys: Set<SessionKey> { Set(looking.values) }

    /// Evaluates one key against the counters known now and saves what the model says to save.
    private func evaluate(_ key: SessionKey, isSeen: Bool) -> FocusActivityState {
        let result = FocusActivityModel.evaluate(current: counters[key], saved: store.marks(for: key), isSeen: isSeen)
        if let saved = result.saved, saved != store.marks(for: key) { store.save(saved, for: key) }
        return result.state
    }

    private func apply(_ state: FocusActivityState, to key: SessionKey, in map: inout [SessionKey: FocusActivityState]) {
        if state == .none { map.removeValue(forKey: key) } else { map[key] = state }
    }

    private func publish(_ next: [SessionKey: FocusActivityState]) {
        guard next != states else { return }
        states = next
        changes.send()
    }
}

// MARK: - What counts as seen

public enum SessionSeenRule {
    /// A hosted chat's end is on screen: the measured place is `.atEnd` AND both rects are real.
    /// (`ConversationScroll.place` returns `.atEnd` for unmeasured input; that must never count.)
    public static func endOnScreen(place: ConversationScroll.Place, content: CGRect, visible: CGRect) -> Bool {
        place == .atEnd && !content.isNull && !content.isEmpty && !visible.isNull && !visible.isEmpty
    }

    /// The primary transcript's end sentinel is inside the visible rect (within `endSlack` below it).
    public static func endVisible(end: CGRect, visible: CGRect) -> Bool {
        guard !end.isNull, !visible.isNull, !visible.isEmpty else { return false }
        return end.minY <= visible.maxY + ConversationScroll.endSlack && end.maxY >= visible.minY
    }
}

// MARK: - Reporter

/// One view's report to the tracker: looking only while the end is on screen, the scene is active, no
/// cover is up and the content is live. Held in a view's `@State`.
@MainActor
public final class SessionSeenReporter {
    public struct Inputs: Equatable {
        public var sceneActive: Bool
        public var coverUp: Bool
        public var contentLive: Bool

        public init(sceneActive: Bool, coverUp: Bool, contentLive: Bool) {
            self.sceneActive = sceneActive
            self.coverUp = coverUp
            self.contentLive = contentLive
        }
    }

    private let id = UUID()
    private weak var tracker: SessionActivityTracker?
    private var key: SessionKey?
    private var reported: SessionKey?

    public init() {}

    public var endOnScreen = false {
        didSet { if endOnScreen != oldValue { report() } }
    }

    public var inputs = Inputs(sceneActive: false, coverUp: false, contentLive: false) {
        didSet {
            guard inputs != oldValue else { return }
            if !inputs.contentLive { endOnScreen = false }
            report()
        }
    }

    /// Idempotent. A new key re-reports (and the old one stops being looked at). Not called `attach`: the
    /// iOS policy tests reserve `.attach(` for the picture tray.
    public func follow(_ tracker: SessionActivityTracker, key: SessionKey) {
        if self.tracker === tracker, self.key == key { return }
        self.tracker = tracker
        self.key = key
        report()
    }

    public func stop() {
        endOnScreen = false
        if reported != nil {
            reported = nil
            tracker?.setLooking(viewer: id, at: nil)
        }
    }

    private func report() {
        guard let tracker, let key else { return }
        let looking = endOnScreen && inputs.sceneActive && !inputs.coverUp && inputs.contentLive
        let target: SessionKey? = looking ? key : nil
        guard target != reported else { return }
        reported = target
        tracker.setLooking(viewer: id, at: target)
    }
}

// MARK: - Row marker

public enum SessionRowMarker: Equatable {
    public enum Extent: Equatable { case full, half }

    case none
    /// The leading bar: `.full` for unread replies (`unread` of them), `.half` for activity (`unread` is 0).
    case bar(Extent, unread: UInt64)
    case problem(ProblemKind?)

    /// What a Sessions row draws. Approval wins (its orange line is the one signal); an unavailable
    /// feed (not announced, not connected, last-known) draws nothing.
    public static func make(state: FocusActivityState, waitingForApproval: Int, available: Bool) -> SessionRowMarker {
        guard available, waitingForApproval <= 0 else { return .none }
        switch state {
        case .none: return .none
        case .activity: return .bar(.half, unread: 0)
        case .unread(let count): return .bar(.full, unread: count)
        case .problem(let kind): return .problem(kind)
        }
    }

    /// What VoiceOver adds to the row's label; `nil` for `.none`.
    public var accessibilityPhrase: String? {
        switch self {
        case .none: return nil
        case .bar(.full, let count): return SessionMarkerCopy.unread(count: count)
        case .bar(.half, _): return SessionMarkerCopy.activity
        case .problem(let kind): return SessionMarkerCopy.problem(kind)
        }
    }

    /// The red line under the title; only for a problem.
    public var problemLine: String? {
        if case .problem(let kind) = self { return SessionMarkerCopy.problem(kind) }
        return nil
    }
}

public enum SessionMarkerCopy {
    public static let activity = "Activity"

    public static func unread(count: UInt64) -> String {
        count == 1 ? "New reply" : "\(count) new replies"
    }

    public static func problem(_ kind: ProblemKind?) -> String {
        "Problem: " + (kind ?? .unknown).summary
    }
}
