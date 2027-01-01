import Foundation

/// Keeps the sidebar's order on this Mac: an app preference only (no daemon, wire or MCP).
/// One store is shared by every window; each `TabBarView` rebuilds when `byRepo` changes.
final class FocusListOrganizationStore: ObservableObject {

    static let shared = FocusListOrganizationStore(defaults: .standard)

    /// What a new sidebar uses: the app-wide store, except under tests, where each gets a private one that
    /// saves nothing, so one test's order can never leak into another's (or into the operator's defaults).
    static func forNewSidebar() -> FocusListOrganizationStore {
        NostromoHome.isRunningUnderTests ? FocusListOrganizationStore(defaults: nil) : shared
    }

    static let byRepoKey = "nostromo.sidebar.organization.byRepo.v1"

    @Published private(set) var byRepo: FocusListOrder

    private let defaults: UserDefaults?

    /// `nil` never persists.
    init(defaults: UserDefaults?) {
        self.defaults = defaults
        let saved = defaults?.data(forKey: Self.byRepoKey)
        byRepo = saved.flatMap { try? JSONDecoder().decode(FocusListOrder.self, from: $0) } ?? .empty
    }

    /// The saved order reconciled with `focuses`, written only when that changed it. An empty list is not
    /// news (a sidebar that has not been given its focuses yet), so it never prunes the saved order.
    @discardableResult
    func reconciled(with focuses: [Focus]) -> FocusListOrder {
        guard !focuses.isEmpty else { return byRepo }
        commit(FocusListOrder.reconcile(byRepo, with: focuses))
        return byRepo
    }

    @discardableResult
    func moveFocus(id: String, by delta: Int) -> FocusListOrder.MoveResult {
        apply(byRepo.moveFocus(id: id, by: delta))
    }

    @discardableResult
    func moveFocus(id: String, toIndex: Int) -> FocusListOrder.MoveResult {
        apply(byRepo.moveFocus(id: id, toIndex: toIndex))
    }

    @discardableResult
    func moveRepoGroup(org: String, repo: String, by delta: Int) -> FocusListOrder.MoveResult {
        apply(byRepo.moveRepoGroup(org: org, repo: repo, by: delta))
    }

    @discardableResult
    func moveRepoGroup(org: String, repo: String, toIndex: Int) -> FocusListOrder.MoveResult {
        apply(byRepo.moveRepoGroup(org: org, repo: repo, toIndex: toIndex))
    }

    private func apply(_ move: FocusListOrder.Move) -> FocusListOrder.MoveResult {
        commit(move.order)
        return move.result
    }

    private func commit(_ order: FocusListOrder) {
        guard order != byRepo else { return }
        if let data = try? JSONEncoder().encode(order) {
            defaults?.set(data, forKey: Self.byRepoKey)
        }
        byRepo = order
    }
}
