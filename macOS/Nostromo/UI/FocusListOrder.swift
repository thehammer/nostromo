import Foundation

// The operator's own order for the sidebar's "By Repo" list (docs/prds/focus-list-organization.md).
// Pure: no views, no storage. Positions are stored as ordered id lists per section, so a new focus simply
// appends and an index-based drop is a list move.

struct FocusListOrder: Codable, Equatable {

    /// Org → repo names, in order.
    var repoGroups: [String: [String]]
    /// Section key (`sectionKey`) → focus ids, in order. A section is an org's no-repo block or one repo group.
    /// Built-ins are never in one.
    var members: [String: [String]]

    init(repoGroups: [String: [String]] = [:], members: [String: [String]] = [:]) {
        self.repoGroups = repoGroups
        self.members = members
    }

    static let empty = FocusListOrder()

    private static let separator: Character = "\u{1F}"

    /// `"<org>\u{1F}"` for the org's no-repo block, `"<org>\u{1F}<repoName>"` for a repo group.
    static func sectionKey(org: String, repo: String? = nil) -> String {
        org + String(separator) + (repo ?? "")
    }

    // MARK: - Reconcile

    /// The saved order brought up to date with the focuses that exist: ids and repos that are gone are
    /// dropped, unseen ones are appended LAST in their section (and unseen repos last among their org's
    /// groups). Unseen entries go in today's order (repos alphabetical, focuses by agent tag then id, the
    /// no-repo block by agent tag), which is also how a section with nothing saved is seeded. Idempotent.
    static func reconcile(_ saved: FocusListOrder, with focuses: [Focus]) -> FocusListOrder {
        var repos: [String: Set<String>] = [:]
        var sections: [String: [Focus]] = [:]
        for focus in focuses where focus.isReorderable {
            let org = focus.effectiveOrg
            if focus.projectPath == nil {
                sections[sectionKey(org: org), default: []].append(focus)
            } else if let repo = focus.repoName, !repo.isEmpty {
                repos[org, default: []].insert(repo)
                sections[sectionKey(org: org, repo: repo), default: []].append(focus)
            }
        }

        var result = FocusListOrder()
        for (org, present) in repos {
            result.repoGroups[org] = merge(saved.repoGroups[org], present: present.sorted())
        }
        for (key, section) in sections {
            // `sorted` is not documented as stable, so the input position breaks a tie between equal agents.
            let isNoRepo = key.last == separator
            let seeded = section.enumerated().sorted { lhs, rhs in
                if lhs.element.agentTag != rhs.element.agentTag { return lhs.element.agentTag < rhs.element.agentTag }
                return isNoRepo ? lhs.offset < rhs.offset : lhs.element.id < rhs.element.id
            }
            result.members[key] = merge(saved.members[key], present: seeded.map(\.element.id))
        }
        return result
    }

    /// `saved` without what is no longer `present` (or repeats), then the rest of `present` in its own order.
    private static func merge(_ saved: [String]?, present: [String]) -> [String] {
        let exists = Set(present)
        var seen = Set<String>()
        var result: [String] = []
        for entry in (saved ?? []) + present where exists.contains(entry) && seen.insert(entry).inserted {
            result.append(entry)
        }
        return result
    }

    // MARK: - Moves

    enum MoveResult: Equatable {
        /// `position` is 1-based among `of`; `in` names the repo (a group's members) or the org.
        case moved(position: Int, of: Int, in: String)
        /// Already as far as it goes (or dropped where it was).
        case atEdge
        /// A built-in, or not in the list.
        case notMovable
    }

    typealias Move = (order: FocusListOrder, result: MoveResult)

    func moveFocus(id: String, by delta: Int) -> Move {
        moveFocus(id: id) { $0 + delta }
    }

    /// `toIndex` is the 0-based place in the focus's section (or among the repo groups), clamped.
    func moveFocus(id: String, toIndex: Int) -> Move {
        moveFocus(id: id, clamping: true) { _ in toIndex }
    }

    func moveRepoGroup(org: String, repo: String, by delta: Int) -> Move {
        moveRepoGroup(org: org, repo: repo) { $0 + delta }
    }

    func moveRepoGroup(org: String, repo: String, toIndex: Int) -> Move {
        moveRepoGroup(org: org, repo: repo, clamping: true) { _ in toIndex }
    }

    private func moveFocus(id: String, clamping: Bool = false, to target: (Int) -> Int) -> Move {
        guard let section = members.first(where: { $0.value.contains(id) }) else { return (self, .notMovable) }
        let (key, ids) = (section.key, section.value)
        let parts = key.split(separator: Self.separator, maxSplits: 1, omittingEmptySubsequences: false).map(String.init)
        let org = parts.first ?? ""
        let repo = parts.count > 1 ? parts[1] : ""
        // The only focus of a repo is that repo's row: it moves the group.
        if !repo.isEmpty, ids.count == 1 {
            return moveRepoGroup(org: org, repo: repo, clamping: clamping, to: target)
        }
        guard let moved = Self.move(id, in: ids, clamping: clamping, to: target) else { return (self, .atEdge) }
        var order = self
        order.members[key] = moved.list
        return (order, .moved(position: moved.index + 1, of: ids.count, in: repo.isEmpty ? org : repo))
    }

    private func moveRepoGroup(org: String, repo: String, clamping: Bool = false, to target: (Int) -> Int) -> Move {
        guard let repos = repoGroups[org], repos.contains(repo) else { return (self, .notMovable) }
        guard let moved = Self.move(repo, in: repos, clamping: clamping, to: target) else { return (self, .atEdge) }
        var order = self
        order.repoGroups[org] = moved.list
        return (order, .moved(position: moved.index + 1, of: repos.count, in: org))
    }

    /// Nil when the entry would not change place.
    private static func move(_ entry: String, in list: [String], clamping: Bool,
                             to target: (Int) -> Int) -> (list: [String], index: Int)? {
        guard let from = list.firstIndex(of: entry) else { return nil }
        var to = target(from)
        if clamping { to = min(max(to, 0), list.count - 1) }
        guard to != from, list.indices.contains(to) else { return nil }
        var result = list
        result.remove(at: from)
        result.insert(entry, at: to)
        return (result, to)
    }
}

extension Focus {
    /// Whether the operator can move this focus. Built-ins never move, and neither does a pathless focus of a
    /// built-in agent: the sidebar lists it with the built-ins (`sortedPathlessFocuses`).
    var isReorderable: Bool {
        !isBuiltIn && !(projectPath == nil && sidebarBuiltInOrder.contains(agentTag))
    }
}
