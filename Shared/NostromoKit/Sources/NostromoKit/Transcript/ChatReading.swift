import Foundation

/// The Focus reading of one turn's drawn items: the Mac's Focus rule (`FocusPlanner` +
/// `FocusFoldResolver`) applied to items a client already draws. Pure: no view, no store.
///
/// The client hands over the ids of the items it draws, the position (in the blocks the plan was
/// made from) each item stands for, and the planner's items. The result says which items are drawn
/// as themselves and which sit behind a fold, with the Kit's own words for each fold. Nothing is
/// ever lost: when the plan and the drawn items do not line up exactly, the turn is drawn unfolded.
public enum ChatReading {

    public struct Row: Equatable, Sendable, Identifiable {
        /// `i:<first item id>` or `f:<fold key>`.
        public let id: String
        public let kind: Kind

        public enum Kind: Equatable, Sendable {
            /// Item ids drawn as themselves, in order.
            case items([String])
            case fold(Fold)
        }
    }

    public struct Fold: Equatable, Sendable {
        public enum Source: Equatable, Sendable { case activity, toolGroup }

        /// `ActivitySegment.key` / `ToolGroup.key`.
        public let key: String
        public let source: Source
        public let title: String
        public let accessibilityLabel: String
        public let failedCount: Int
        /// Activity: the segment is live. Group: it is running.
        public let isLive: Bool
        public let startsOpen: Bool
        /// Item ids inside, in order. Never empty.
        public let memberIds: [String]
    }

    /// - Parameters:
    ///   - itemIds: the drawn items' ids, in order.
    ///   - positions: parallel to `itemIds`: the index, in the blocks `plan` was made from, of the
    ///     block each item stands for (a call's index for a tool or agent row).
    ///   - plan: `FocusPlanner.plan` of those blocks.
    ///   - blankItemIds: the drawn items whose block is whitespace-only text outside a tool group. The
    ///     Mac's plan places no such text, and it draws as nothing, so these are left out of the rows
    ///     rather than forcing the turn to draw unfolded. An item with any visible character is never
    ///     named here (the caller decides from the text itself), so no real text can be dropped.
    public static func rows(itemIds: [String], positions: [Int], plan: [FocusItem],
                            blankItemIds: Set<String> = []) -> [Row] {
        guard itemIds.count == positions.count else { return [unfolded(itemIds)] }
        var idAt: [Int: String] = [:]
        for (id, position) in zip(itemIds, positions) { idAt[position] = id }
        func ids(_ indices: [Int]) -> [String] { indices.compactMap { idAt[$0] } }

        var kinds: [(id: String, kind: Row.Kind)] = []
        func append(items: [String]) {
            guard !items.isEmpty else { return }
            if let last = kinds.last, case .items(let before) = last.kind {
                kinds[kinds.count - 1] = (last.id, .items(before + items))
            } else {
                kinds.append(("i:\(items[0])", .items(items)))
            }
        }
        func append(fold: Fold) {
            guard !fold.memberIds.isEmpty else { return }
            kinds.append(("f:\(fold.key)", .fold(fold)))
        }

        for item in plan {
            switch item {
            case .message(let message):
                append(items: ids(message.blockIndices))
            case .boundary(let index):
                append(items: ids([index]))
            case .group(let group):
                if group.callCount >= 2 {
                    append(fold: Fold(
                        key: group.key, source: .toolGroup,
                        title: ToolGroupSummary.runningTitle(for: group) ?? ToolGroupSummary.plainText(for: group),
                        accessibilityLabel: ToolGroupSummary.accessibilityLabel(for: group),
                        failedCount: group.failedCount, isLive: group.state == .running,
                        startsOpen: FocusFoldResolver.isOpen(.toolGroup, mode: .focus, explicit: nil, auto: nil,
                                                             derivedStuck: group.isStuck),
                        memberIds: ids(group.callIndices)))
                } else {
                    append(items: ids(group.callIndices))
                }
            case .activity(let segment):
                var members: [Int] = []
                for member in segment.members {
                    switch member {
                    case .message(let message): members += message.blockIndices
                    case .group(let group): members += group.callIndices
                    }
                }
                append(fold: Fold(
                    key: segment.key, source: .activity,
                    title: ActivitySummary.plainText(for: segment),
                    accessibilityLabel: ActivitySummary.accessibilityLabel(for: segment),
                    failedCount: segment.failedCount, isLive: segment.isLive,
                    startsOpen: FocusFoldResolver.isOpen(.activityRow, mode: .focus, explicit: nil, auto: nil,
                                                         derivedStuck: false),
                    memberIds: ids(members)))
            }
        }

        let flattened = kinds.flatMap { entry -> [String] in
            switch entry.kind {
            case .items(let ids): return ids
            case .fold(let fold): return fold.memberIds
            }
        }
        guard flattened.filter({ !blankItemIds.contains($0) }) == itemIds.filter({ !blankItemIds.contains($0) })
        else { return [unfolded(itemIds)] }
        return kinds.map { Row(id: $0.id, kind: $0.kind) }
    }

    /// True when `rows` is the safety fallback: the plan and the drawn items did not line up, so the
    /// whole turn is one unfolded row.
    public static func isUnfolded(_ rows: [Row]) -> Bool {
        rows.count == 1 && rows[0].id == unfoldedId
    }

    private static let unfoldedId = "i:all"

    private static func unfolded(_ itemIds: [String]) -> Row {
        Row(id: unfoldedId, kind: .items(itemIds))
    }
}

/// The words of the view-mode control.
public enum ChatReadingCopy {
    public static let menuLabel = "Chat view"
    public static let focus = "Focus"
    public static let allActivity = "All activity"

    public static func accessibilityValue(_ mode: TranscriptViewMode) -> String {
        switch mode {
        case .focus: return "Focus, activity folded"
        case .allActivity: return "All activity"
        }
    }
}
