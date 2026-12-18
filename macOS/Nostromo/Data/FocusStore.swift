import Foundation
import Combine
import NostromoKit

final class FocusStore {
    static let shared = FocusStore()

    @Published private(set) var focuses: [Focus]

    /// Fires once per focus actually removed — never on a no-op double-remove
    /// or a built-in (`remove(_:)` guards both). A `PassthroughSubject`, NOT
    /// `@Published`: eviction (see `AppStore.evictPerFocusState`) must run
    /// once per removal EVENT, not once per new subscriber replaying the
    /// current value — same precedent as `AppStore.decisionRequests` /
    /// `FileWatchers.shared.thresholdEvents`.
    let focusRemovals = PassthroughSubject<Focus, Never>()

    /// The `focuses.json` this store persists to (internal: tests assert the shared one lives in `NostromoHome`).
    let storageURL: URL

    /// Where the last welcome's disabled-agent set is cached (`[String]`), so a
    /// launch does not flash hidden agents before the first welcome arrives.
    /// `nil` (the test seam default) never persists.
    private let defaults: UserDefaults?
    static let disabledAgentsDefaultsKey = "nostromo.disabledAgents"

    private convenience init() {
        let dir = NostromoHome.current
            .appendingPathComponent(".nostromo")
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let cached = UserDefaults.standard.stringArray(forKey: Self.disabledAgentsDefaultsKey) ?? []
        self.init(storageURL: dir.appendingPathComponent("focuses.json"),
                  enabledAgents: EnabledAgents(disabled: Set(cached)),
                  defaults: .standard)
    }

    /// Test seam: a store backed by an arbitrary file (never the real `~/.nostromo`).
    init(storageURL: URL, enabledAgents: EnabledAgents = .all, defaults: UserDefaults? = nil) {
        self.storageURL = storageURL
        self.defaults = defaults
        focuses = Focus.builtIns(enabled: enabledAgents) + Self.load(from: storageURL)
    }

    /// Show only the built-ins the daemon runs (from its `welcome`). The
    /// daemon is the source of truth; the cached copy only avoids a launch flicker.
    /// Built-ins are never persisted, so this does not `save()`.
    func applyEnabledAgents(_ enabled: EnabledAgents) {
        defaults?.set(Array(enabled.disabled).sorted(), forKey: Self.disabledAgentsDefaultsKey)
        let wanted = Focus.builtIns(enabled: enabled)
        let currentBuiltIns = focuses.filter(\.isBuiltIn)
        guard currentBuiltIns.map(\.id) != wanted.map(\.id) else { return }
        let hidden = currentBuiltIns.filter { b in !wanted.contains { $0.id == b.id } }
        focuses = wanted + focuses.filter { !$0.isBuiltIn }
        // Same ordering contract as `remove(_:)`: mutate first, then announce,
        // so AppStore.evictPerFocusState detaches the hidden agent's session
        // after MainLayout's `$focuses` sink has switched away from it.
        for f in hidden { focusRemovals.send(f) }
    }

    /// Set (or, with nil/blank, clear) the label of a dynamic focus. Returns false
    /// for built-ins and unknown ids. Only `label` changes: `id` and `sessionTag`
    /// are the stable identity for panes, layouts and the daemon session.
    @discardableResult
    func rename(id: String, label: String?) -> Bool {
        guard let idx = focuses.firstIndex(where: { $0.id == id }), !focuses[idx].isBuiltIn else {
            return false
        }
        let normalized = Focus.normalizedLabel(label)
        guard focuses[idx].label != normalized else { return true }
        focuses[idx].label = normalized
        save()
        return true
    }

    func add(_ focus: Focus) {
        guard !focuses.contains(where: { $0.id == focus.id }) else { return }
        focuses.append(focus)
        save()
    }

    /// The focus with this session tag sent its first new message: it no longer says "resumed".
    func clearResumed(tag: String) {
        guard let idx = focuses.firstIndex(where: { $0.sessionTag == tag }),
              focuses[idx].resumedAt != nil else { return }
        focuses[idx].resumedAt = nil
        save()
    }

    /// Apply an auto-generated session summary to the focus whose `sessionTag`
    /// matches `tag`.  Idempotent: no-ops when the summary is already equal.
    func updateSummary(tag: String, summary: String) {
        guard let idx = focuses.firstIndex(where: { $0.sessionTag == tag }) else { return }
        guard focuses[idx].sessionSummary != summary else { return }
        focuses[idx].sessionSummary = summary
        save()
    }

    /// Set the org of a dynamic focus (from the repo-remote inference). Idempotent;
    /// no-ops for unknown ids and built-ins.
    func updateOrg(id: String, org: String?) {
        guard let idx = focuses.firstIndex(where: { $0.id == id }), !focuses[idx].isBuiltIn,
              focuses[idx].org != org else { return }
        focuses[idx].org = org
        save()
    }

    /// "Keep Session Running": saves (which pushes the registry) like `setLabel`.
    func setKeepRunning(_ keep: Bool, for id: String) {
        guard let idx = focuses.firstIndex(where: { $0.id == id }), !focuses[idx].isBuiltIn,
              focuses[idx].keepRunning != keep else { return }
        focuses[idx].keepRunning = keep
        save()
    }

    func remove(_ focus: Focus) {
        guard !focus.isBuiltIn else { return }
        // Guard on membership so a double-remove (e.g. two windows racing a
        // close on the same tab) never sends `focusRemovals` twice for one
        // focus — `AppStore.evictPerFocusState` must run exactly once per
        // actual removal.
        guard focuses.contains(where: { $0.id == focus.id }) else { return }
        focuses.removeAll { $0.id == focus.id }
        save()
        // `focusRemovals` fires AFTER `focuses` is mutated and saved — never
        // before. `@Published` notifies `$focuses` subscribers (via
        // `willSet`) synchronously at the point of mutation, but every real
        // subscriber (MainLayout, AppStore's registry push) uses
        // `.receive(on: DispatchQueue.main)`, which defers the actual sink
        // invocation to an enqueued `DispatchQueue.main.async` block rather
        // than running it inline. Because `DispatchQueue.main` is FIFO, that
        // block is enqueued strictly before the one this `send` enqueues on
        // `AppStore`'s `focusRemovals` subscriber — so every `$focuses`
        // observer (in particular `MainLayout`, which releases its cached
        // view for this focus) has already run by the time eviction does.
        // That ordering is what stops `AppStore.session(for:)` — a lazy
        // creator — from recreating the very session eviction just removed.
        // Reversing these two lines (or collapsing them into one signal)
        // silently reintroduces that resurrection with no test failing
        // anywhere else; see `PerFocusEvictionWiringTests`.
        focusRemovals.send(focus)
    }

    func save() {
        let dynamic = focuses.filter { !$0.isBuiltIn }
        if let data = try? JSONEncoder().encode(dynamic) {
            try? data.write(to: storageURL, options: .atomic)
        }
    }

    /// Project the live focus list into the daemon wire shape (Phase 1: registry push).
    func wireProjection() -> [NostromodClient.FocusMetaWire] {
        focuses.map { f in
            NostromodClient.FocusMetaWire(
                tag:             f.sessionTag,
                display_name:    f.displayName,
                agent_name:      f.agentTag,
                project_name:    f.repoName,
                org:             f.effectiveOrg,
                is_built_in:     f.isBuiltIn,
                session_summary: f.sessionSummary,
                initial_model:   f.initialModel,
                initial_effort:  f.initialEffort,
                no_codebase:     f.noCodebase ? true : nil,
                label:           Focus.normalizedLabel(f.label),
                cwd:             f.isBuiltIn ? nil : f.sessionWorkingDirectory,
                keep_running:    (f.isBuiltIn || f.keepRunning) ? nil : false
            )
        }
    }

    private static func load(from url: URL) -> [Focus] {
        guard let data = try? Data(contentsOf: url),
              let decoded = try? JSONDecoder().decode([Focus].self, from: data)
        else { return [] }
        return decoded.filter { !$0.isBuiltIn }
    }
}

/// The create decision, shared by the UI and its tests.
enum FocusCreation {
    /// Always a new session: several per agent+repo are allowed, told apart by
    /// label / branch (see `buildNavRows`). Never switches to an existing match.
    ///
    /// `flushRegistry` sends the focus registry to the daemon *now*, before the focus is switched
    /// to (which starts its session): the registry carries the model chosen in the create sheet,
    /// and the daemon must have it before the spawn reads it. The usual push is debounced.
    static func commit(_ focus: Focus, store: FocusStore, flushRegistry: () -> Void = {},
                       alwaysFlush: Bool = false, switch switchTo: (Focus) -> Void) {
        store.add(focus)
        if alwaysFlush || focus.initialModel != nil { flushRegistry() }
        switchTo(focus)
    }

    /// What the New Focus sheet's callback does for a focus it hands over. A resumed conversation always
    /// flushes: the daemon reserved the tag and needs the registry entry before the spawn.
    static func commitFromSheet(_ focus: Focus, store: FocusStore, flushRegistry: () -> Void,
                                switch switchTo: (Focus) -> Void) {
        commit(focus, store: store, flushRegistry: flushRegistry,
               alwaysFlush: focus.resumedAt != nil || focus.noCodebase, switch: switchTo)
    }
}
