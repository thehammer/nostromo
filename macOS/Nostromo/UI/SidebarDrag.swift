import CoreGraphics
import Foundation

// The rules of dragging a focus or a repo group in the sidebar (docs/prds/focus-list-organization.md).
// Pure: no views. A drag names what it holds and where it aims by identity (ids and repo names), never by
// views or row indices, so the list can change under it.

/// What a drag holds.
enum DragSubject: Equatable {
    case focus(String)
    case repoGroup(org: String, repo: String)
}

/// The list a subject moves within: a section's focuses, or an org's repo groups.
enum DropScope: Hashable {
    case focuses(sectionKey: String)
    case repoGroups(org: String)
}

/// A gap in one scope of the snapshot: 0 is above the first entry, `count` below the last (the dragged
/// entry is one of the entries).
struct DropTarget: Equatable {
    let scope: DropScope
    let index: Int
}

/// The row layout as it was when a drag began, in flipped list coordinates. It does not change while the
/// drag is live.
struct SidebarDragSnapshot {

    private struct Entry {
        let id: String
        /// A focus row, or a whole repo group block (header and rows).
        let frame: CGRect
    }

    private struct Section {
        var entries: [Entry] = []
        /// Where the legal region starts: the first entry, or the repo header above it.
        var top: CGFloat
        var indented = false
    }

    private struct Grab {
        let subject: DragSubject
        let frame: CGRect
        let scope: DropScope
    }

    private var sections: [DropScope: Section] = [:]
    private var grabs: [Grab] = []

    /// `rows` and `frames` are parallel.
    init(rows: [NavRow], frames: [CGRect]) {
        var index = 0
        while index < min(rows.count, frames.count) {
            switch rows[index] {
            case .orgHeader:
                break
            case .repoHeader(let repo):
                let header = frames[index]
                var members: [(focus: Focus, frame: CGRect)] = []
                while index + 1 < min(rows.count, frames.count), case .focus(let focus, _, _, true) = rows[index + 1] {
                    index += 1
                    members.append((focus, frames[index]))
                }
                guard let first = members.first, let last = members.last else { break }
                let org = first.focus.effectiveOrg
                addGroup(org: org, repo: repo, block: header.union(last.frame), grabbedBy: header)
                let scope = DropScope.focuses(sectionKey: FocusListOrder.sectionKey(org: org, repo: repo))
                for member in members where member.focus.isReorderable {
                    add(member.focus.id, frame: member.frame, to: scope, top: header.minY, indented: true)
                    grabs.append(Grab(subject: .focus(member.focus.id), frame: member.frame, scope: scope))
                }
            case .focus(let focus, _, _, _):
                guard focus.isReorderable else { break }
                let frame = frames[index]
                if focus.projectPath == nil {
                    let scope = DropScope.focuses(sectionKey: FocusListOrder.sectionKey(org: focus.effectiveOrg))
                    add(focus.id, frame: frame, to: scope, top: frame.minY, indented: false)
                    grabs.append(Grab(subject: .focus(focus.id), frame: frame, scope: scope))
                } else if let repo = focus.repoName, !repo.isEmpty {
                    // A repo's only focus is that repo's row: dragging it drags the group.
                    addGroup(org: focus.effectiveOrg, repo: repo, block: frame, grabbedBy: frame)
                }
            }
            index += 1
        }
    }

    private mutating func add(_ id: String, frame: CGRect, to scope: DropScope, top: CGFloat, indented: Bool) {
        var section = sections[scope] ?? Section(top: top, indented: indented)
        section.entries.append(Entry(id: id, frame: frame))
        sections[scope] = section
    }

    private mutating func addGroup(org: String, repo: String, block: CGRect, grabbedBy frame: CGRect) {
        let scope = DropScope.repoGroups(org: org)
        add(repo, frame: block, to: scope, top: block.minY, indented: false)
        grabs.append(Grab(subject: .repoGroup(org: org, repo: repo), frame: frame, scope: scope))
    }

    /// What a press at `y` would drag: nil on org headers, built-ins and empty space.
    func subject(atY y: CGFloat) -> DragSubject? {
        grabs.first { y >= $0.frame.minY && y < $0.frame.maxY }?.subject
    }

    /// The grabbed row, or the grabbed repo header.
    func frame(of subject: DragSubject) -> CGRect? {
        grabs.first { $0.subject == subject }?.frame
    }

    fileprivate func scope(of subject: DragSubject) -> DropScope? {
        grabs.first { $0.subject == subject }?.scope
    }

    /// Focus ids, or repo names, in order.
    func ids(in scope: DropScope) -> [String] {
        sections[scope]?.entries.map(\.id) ?? []
    }

    /// The top of the entry after the gap, or the bottom of the last one.
    func lineY(for target: DropTarget) -> CGFloat {
        guard let entries = sections[target.scope]?.entries, let last = entries.last else { return 0 }
        return entries.indices.contains(target.index) ? entries[target.index].frame.minY : last.frame.maxY
    }

    func isIndented(_ target: DropTarget) -> Bool {
        sections[target.scope]?.indented ?? false
    }

    /// The gap at `y` in `scope`: nil outside the scope's own region. The upper half of an entry is the gap
    /// before it, the lower half the gap after it.
    fileprivate func gap(atY y: CGFloat, in scope: DropScope) -> Int? {
        guard let section = sections[scope], let last = section.entries.last,
              y >= section.top, y <= last.frame.maxY else { return nil }
        return section.entries.firstIndex { y < $0.frame.midY } ?? section.entries.count
    }
}

enum SidebarDrag {

    /// How far the pointer moves from the press before it is a drag and not a click.
    static let threshold: CGFloat = 4

    static func isDrag(from start: CGPoint, to point: CGPoint) -> Bool {
        hypot(point.x - start.x, point.y - start.y) >= threshold
    }

    static func legalTargets(for subject: DragSubject, in snapshot: SidebarDragSnapshot) -> [DropTarget] {
        guard let scope = snapshot.scope(of: subject) else { return [] }
        return (0 ... snapshot.ids(in: scope).count).map { DropTarget(scope: scope, index: $0) }
    }

    /// Nil where the subject may not go: no line is shown and a drop there does nothing.
    static func target(for subject: DragSubject, atY y: CGFloat, in snapshot: SidebarDragSnapshot) -> DropTarget? {
        guard let scope = snapshot.scope(of: subject), snapshot.ids(in: scope).count > 1,
              let index = snapshot.gap(atY: y, in: scope) else { return nil }
        return DropTarget(scope: scope, index: index)
    }

    /// Where `subject` ends up in `current` (the list as it is now) for a drop in gap `gap` of `snapshot` (the
    /// list as the operator saw it): after the entry that was above the line, else before the one that was
    /// below it, else at the gap's number, clamped. Nil when the subject is gone or has nothing to move among.
    static func resolvedIndex(gap: Int, snapshot: [String], subject: String, current: [String]) -> Int? {
        guard current.count > 1, current.contains(subject) else { return nil }
        let rest = current.filter { $0 != subject }
        let gap = min(max(gap, 0), snapshot.count)
        if let above = snapshot[..<gap].last(where: { $0 != subject }), let index = rest.firstIndex(of: above) {
            return index + 1
        }
        if let below = snapshot[gap...].first(where: { $0 != subject }), let index = rest.firstIndex(of: below) {
            return index
        }
        let own = snapshot.firstIndex(of: subject)
        let place = own.map { $0 < gap ? gap - 1 : gap } ?? gap
        return min(max(place, 0), current.count - 1)
    }

    static let autoScrollZone: CGFloat = 24
    private static let autoScrollTopSpeed: CGFloat = 12

    /// Points to scroll per tick. `pointerY` is measured from the top of the visible list: negative near the
    /// top, positive near the bottom, faster nearer the edge, 0 elsewhere.
    static func autoScrollSpeed(pointerY: CGFloat, visibleHeight: CGFloat) -> CGFloat {
        guard pointerY >= 0, pointerY <= visibleHeight else { return 0 }
        if pointerY < autoScrollZone {
            return -autoScrollTopSpeed * (autoScrollZone - pointerY) / autoScrollZone
        }
        let bottomZone = visibleHeight - autoScrollZone
        if pointerY > bottomZone {
            return autoScrollTopSpeed * (pointerY - bottomZone) / autoScrollZone
        }
        return 0
    }
}
