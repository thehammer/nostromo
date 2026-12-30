import SwiftUI
import NostromoKit

/// Observable bridge between `PaneContentNSView` (AppKit) and `PaneContentHost`
/// (SwiftUI). Content updates flow through `@Published content`/`freshness`
/// rather than replacing the hosting view's `rootView`, which is what lets
/// SwiftUI's own diffing preserve scroll position and list-item identity
/// across a content refresh (`PaneContentNSView.update` is the only writer of
/// `content`/`freshness` — it skips the write entirely when content is
/// unchanged). `onLoadPR`/`onApprovePR` are injected exactly once, in
/// `DynamicFocusView.makeLeafView` right after construction, and never
/// reassigned on a live instance — `@Published` on them is belt-and-braces
/// for `PaneContentNSView.init`'s ordering (the `NSHostingView` is built
/// before the two injection `didSet`s fire, so a first `body` evaluation
/// could otherwise capture the no-op defaults with no invalidation once the
/// real closures land), not a response to an observed bug.
final class PaneContentModel: ObservableObject {
    @Published var content:   PaneContentWire?
    @Published var freshness: PaneFreshness?
    /// Where to look inside this pane's content, and why (W1 —
    /// curated-agent-views). Nothing in this wedge renders `anchor` or
    /// `emphasis`; `reason` reaches `TabRegionView` via
    /// `DynamicFocusView.updateContent` reading this same value, not by
    /// rendering it here.
    @Published var address:   PaneAddress?
    @Published var onLoadPR:    (String, Int) -> Void = { _, _ in }
    @Published var onApprovePR: (String, Int) -> Void = { _, _ in }
    /// The PR this pane's focus is reviewing right now (its pin), or the one the
    /// operator just clicked — highlighted in a `pr_list`. Written by
    /// `PaneContentNSView` (which follows the pin) and, optimistically, by the
    /// host on a click so the highlight doesn't wait for the daemon round trip.
    @Published var selectedPR: PRRef?
    /// Whether this pane belongs to a Perri focus. Set once by
    /// `DynamicFocusView.makeLeafView`; gates the browser items on a PR row's
    /// context menu.
    @Published var isPerriFocus: Bool = false
    /// The side-pane controls on queue rows (a Perri focus on the Mac only); nil leaves rows as they were.
    @Published var rowActions: PerriRowActions?
    /// The pinned PR, shown as "Reviewing #N" when it is not in the queue.
    @Published var reviewing: ReviewingPR?
    /// Opens a URL in the default browser. Injected so tests can see the call.
    var openExternalURL: (URL) -> Void = PaneContentView.openInDefaultBrowser
    /// This pane's described-interface renderer state (created on first use).
    @MainActor var describedInterface: DescribedInterfaceModel {
        if let existing = describedInterfaceStorage { return existing }
        let created = DescribedInterfaceModel()
        describedInterfaceStorage = created
        return created
    }
    private var describedInterfaceStorage: DescribedInterfaceModel?
    /// Called once per version the described interface drew: `(version, errors)`.
    var onDescribedInterfaceDrawn: ((UInt64, Int) -> Void)?
}

/// Thin SwiftUI wrapper that renders `PaneContentModel`'s current state
/// through the existing `PaneContentView`. Exists only so `PaneContentNSView`
/// can build a single `NSHostingView` once and drive it via `@Published`
/// state instead of tearing it down and rebuilding it on every update.
struct PaneContentHost: View {
    @ObservedObject var model: PaneContentModel

    var body: some View {
        PaneContentView(
            content:     model.content,
            address:     model.address,
            selectedPR:  model.selectedPR,
            onLoadPR:    { repo, number in
                // Highlight the clicked row immediately; the pin (authoritative)
                // confirms or corrects it when the daemon answers.
                model.selectedPR = PRRef(repo: repo, number: number)
                model.onLoadPR(repo, number)
            },
            onApprovePR: model.onApprovePR,
            isPerriFocus: model.isPerriFocus,
            openExternalURL: model.openExternalURL,
            rowActions: model.rowActions,
            reviewing: model.reviewing,
            describedInterface: model.describedInterface,
            onDescribedInterfaceDrawn: { version, errors in
                model.onDescribedInterfaceDrawn?(version, errors)
            }
        )
    }
}

/// SwiftUI renderer for `PaneContentWire` pushed by `set_pane_content`.
///
/// Renders text as a monospaced/markdown-compatible scroll view, and
/// json_snapshot as a generic key-value list — sufficient for the built-in
/// panes (Mother job list, Perri PR queue, Fred inbox, Teri todos) to reach
/// visual parity without duplicating the hand-written NSView implementations.
///
/// `pr_list` renders bucket-grouped `PerriPRRow` components at parity with
/// the legacy `PerriPRList`. Action callbacks are injected by the caller so the
/// view remains dependency-free (no direct store coupling).
///
/// When `content` is nil the pane shows a subtle "waiting for content…" placeholder,
/// which is the normal initial state before an agent's first `set_pane_content` call.
struct PaneContentView: View {
    let content: PaneContentWire?
    /// Where to look inside this pane's content, and why (W1/W5 —
    /// curated-agent-views). `pr_list` reads its `queue_row` anchor/emphasis
    /// to mark a row; the other kinds rendered here have no addressing yet.
    var address: PaneAddress? = nil
    /// The PR to highlight in a `pr_list`: the one under review / just clicked.
    var selectedPR: PRRef? = nil
    /// Called when the user loads a PR from a `pr_list` row. `(repo, number)`
    var onLoadPR:   (String, Int) -> Void = { _, _ in }
    /// Called when the user approves a PR from a `pr_list` row. `(repo, number)`
    var onApprovePR: (String, Int) -> Void = { _, _ in }
    /// Whether the pane belongs to a Perri focus (adds the browser items).
    var isPerriFocus: Bool = false
    /// Opens a URL in the default browser.
    var openExternalURL: (URL) -> Void = PaneContentView.openInDefaultBrowser
    /// Side-pane controls for queue rows; nil on other panes.
    var rowActions: PerriRowActions? = nil
    /// The pinned PR when it is not in the queue.
    var reviewing: ReviewingPR? = nil
    /// The pane's described-interface state; nil draws every `json_snapshot` as the native list.
    var describedInterface: DescribedInterfaceModel? = nil
    /// Called once per version the described interface drew: `(version, errors)`.
    var onDescribedInterfaceDrawn: ((UInt64, Int) -> Void)? = nil

    /// The extra context-menu items for a queue row: in a Perri focus only,
    /// GitHub's Conversation and Files views. Until the in-app side pane lands.
    /// Uses the item's own `url` when it is an `https://github.com/` URL.
    static func browserMenuItems(
        repo: String, number: Int, itemURL: String, isPerriFocus: Bool
    ) -> [(title: String, url: URL)] {
        guard isPerriFocus else { return [] }
        let base = itemURL.hasPrefix("https://github.com/")
            ? itemURL.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            : "https://github.com/\(repo)/pull/\(number)"
        return [("Open Conversation in Browser", base), ("Open Diff in Browser", base + "/files")]
            .compactMap { title, link in URL(string: link).map { (title, $0) } }
    }

    /// The production opener.
    static func openInDefaultBrowser(_ url: URL) {
        ActivationAudit.note("perri-row:open-external-url")
        NSWorkspace.shared.open(url)
    }

    @ViewBuilder
    private func contextMenuItems(for item: PrListItemModel) -> some View {
        Button("Approve") { onApprovePR(item.repo, item.number) }
        if let rowActions {
            Button("Open Conversation in Side Pane") { rowActions.openConversation(item.repo, item.number) }
            Button("Open Diff in Side Pane") { rowActions.openDiff(item.repo, item.number) }
            ForEach(Array(perriTicketKeys(item.tickets, actions: rowActions).enumerated()), id: \.element) { offset, key in
                Button("Open Ticket \(key) in Side Pane") {
                    rowActions.openTicket(item.repo, item.number, key, offset)
                }
            }
        } else {
        ForEach(
            Self.browserMenuItems(repo: item.repo, number: item.number,
                                  itemURL: item.url, isPerriFocus: isPerriFocus),
            id: \.title
        ) { entry in
            Button(entry.title) { openExternalURL(entry.url) }
        }
        }
    }

    /// A queue row: with the side-pane controls overlaid in a Perri focus, the plain row elsewhere.
    @ViewBuilder
    private func queueRow(_ item: PrListItemModel) -> some View {
        let model = item.toRowModel(marked: PRSelection.isMarked(
            repo: item.repo, number: item.number,
            addressMarked: address?.marks(repo: item.repo, number: item.number) ?? false,
            selected: selectedPR))
        if let rowActions {
            PerriQueueRow(model: model, repo: item.repo, number: item.number, actions: rowActions,
                          tickets: item.tickets,
                          onLoad: { onLoadPR(item.repo, item.number) })
        } else {
            NostromoKit.PerriPRRow(model: model, onLoad: { onLoadPR(item.repo, item.number) }, onClear: {})
        }
    }

    private let bucketOrder: [(label: String, key: String)] = [
        ("REVIEW REQUESTED", "requested"),
        ("NEEDS REVIEW",     "needs_review"),
        ("CHANGES REQUESTED","changes_req"),
        ("DEPENDABOT",       "dependabot"),
    ]

    var body: some View {
        ZStack {
            Color.clear
            switch content {
            case nil:
                placeholder
            case .text(let text):
                textView(text)
            case .jsonSnapshot(let value):
                jsonView(value)
            case .describedInterface(_, let value):
                if let describedInterface {
                    DescribedInterfaceView(
                        model: describedInterface,
                        metrics: .mac,
                        onDrawn: onDescribedInterfaceDrawn
                    ) { jsonView(value) }
                } else {
                    jsonView(value)
                }
            case .prList(let items):
                // A frame with no `curation` (a daemon older than the curated queue): the bucket list.
                prListView(items)
            case .curatedPrList(let curated):
                PerriCuratedQueueView(
                    content: curated, actions: rowActions, queue: rowActions?.queue ?? .live,
                    reviewing: reviewing,
                    isMarked: { item in
                        PRSelection.isMarked(
                            repo: item.repo, number: item.number,
                            addressMarked: address?.marks(repo: item.repo, number: item.number) ?? false,
                            selected: selectedPR)
                    },
                    isPerriFocus: isPerriFocus,
                    perriDecisions: isPerriFocus ? AppStore.shared.perriDecisions : nil,
                    perriAuto: isPerriFocus ? AppStore.shared.perriAuto : nil,
                    onLoadPR: onLoadPR, openExternalURL: openExternalURL)
            case .loading:
                loadingView
            case .error(let message):
                errorView(message)
            case .code, .diff:
                // Rendered by `CodeContentView`, an AppKit sibling layered
                // over this hosting view (W2 — curated-agent-views): a gutter,
                // a scroll-to-line, and a marked range have no SwiftUI
                // equivalent. Drawing anything here would show through
                // whenever that view is mid-layout.
                Color.clear
            case .prConversation:
                // Rendered by `ConversationContentView`, an AppKit sibling
                // layered over this hosting view (W3 — curated-agent-views):
                // markdown blocks and comment anchoring have no SwiftUI
                // equivalent here either. Same rationale as `.code`/`.diff`.
                Color.clear
            case .ticket:
                // Rendered by `TicketContentView`, an AppKit sibling layered
                // over this hosting view (W4 — curated-agent-views). Same
                // rationale as `.prConversation`.
                Color.clear
            case .document:
                // Rendered by `DocumentContentView`, an AppKit sibling layered over this hosting
                // view. Same rationale as `.ticket`.
                Color.clear
            case .terminal:
                // A terminal pane is routed by its id to `TerminalPaneHostView` and never reaches
                // this view; the content is only a placeholder for clients that cannot attach.
                EmptyView()
            case .unknown(let raw):
                jsonView(raw)
            }
        }
    }

    // MARK: - pr_list renderer

    @ViewBuilder
    private func prListView(_ items: [PrListItemModel]) -> some View {
        if items.isEmpty {
            VStack {
                Spacer()
                Text("No PRs in queue")
                    .font(.system(size: 11, weight: .regular, design: .monospaced))
                    .foregroundColor(Color(nsColor: .tertiaryLabelColor))
                Spacer()
            }
        } else {
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 0) {
                    if let rowActions, let reviewing,
                       !items.contains(where: { $0.repo == reviewing.repo && $0.number == reviewing.number }) {
                        PerriReviewingRow(
                            reviewing: reviewing, actions: rowActions,
                            tickets: AppStore.shared.perriQueue
                                .first { $0.repo == reviewing.repo && $0.number == reviewing.number }?
                                .tickets ?? [])
                            .padding(.horizontal, 8)
                    }
                    ForEach(bucketOrder, id: \.key) { bucket in
                        let group = items.filter { $0.bucket == bucket.key }
                        if !group.isEmpty {
                            sectionHeader(bucket.label, count: group.count)
                            ForEach(group, id: \.bucketScopedId) { item in
                                queueRow(item)
                                .contextMenu { contextMenuItems(for: item) }
                                .padding(.horizontal, 8)
                            }
                        }
                    }
                    // Overflow bucket — items with an unrecognised bucket string
                    let knownBuckets = Set(bucketOrder.map(\.key))
                    let overflow = items.filter { !knownBuckets.contains($0.bucket) }
                    if !overflow.isEmpty {
                        sectionHeader("OTHER", count: overflow.count)
                        ForEach(overflow, id: \.bucketScopedId) { item in
                            queueRow(item)
                            .contextMenu { contextMenuItems(for: item) }
                            .padding(.horizontal, 8)
                        }
                    }
                }
                .padding(.vertical, 4)
            }
        }
    }

    @ViewBuilder
    private func sectionHeader(_ label: String, count: Int) -> some View {
        HStack {
            Text("\(label)  \(count)")
                .font(.system(size: 9, weight: .semibold))
                .foregroundColor(Color(nsColor: .tertiaryLabelColor))
            Spacer()
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 3)
    }

    // MARK: - Sub-renderers

    // MARK: - Loading / error

    @ViewBuilder
    private var loadingView: some View {
        VStack(spacing: 6) {
            Spacer()
            ProgressView()
                .scaleEffect(0.7)
                .tint(Color(nsColor: .secondaryLabelColor))
            Text("Refreshing…")
                .font(.system(size: 10, weight: .regular, design: .monospaced))
                .foregroundColor(Color(nsColor: .tertiaryLabelColor))
            Spacer()
        }
    }

    @ViewBuilder
    private func errorView(_ message: String) -> some View {
        VStack(spacing: 6) {
            Spacer()
            Image(systemName: "exclamationmark.triangle")
                .font(.system(size: 16))
                .foregroundColor(.orange)
            Text(message)
                .font(.system(size: 11, weight: .regular, design: .monospaced))
                .foregroundColor(Color(nsColor: .secondaryLabelColor))
                .multilineTextAlignment(.center)
                .padding(.horizontal, 16)
            Spacer()
        }
    }

    @ViewBuilder
    private var placeholder: some View {
        VStack {
            Spacer()
            Text("waiting for content…")
                .font(.system(size: 11, weight: .regular, design: .monospaced))
                .foregroundColor(Color(nsColor: .tertiaryLabelColor))
            Spacer()
        }
    }

    @ViewBuilder
    private func textView(_ text: String) -> some View {
        ScrollView {
            Text(text)
                .font(.system(size: 12, weight: .regular, design: .monospaced))
                .foregroundColor(Color(nsColor: .labelColor))
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(8)
                .textSelection(.enabled)
        }
    }

    @ViewBuilder
    private func jsonView(_ value: JSONValue) -> some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0) {
                ForEach(jsonRows(from: value), id: \.key) { row in
                    HStack(alignment: .top, spacing: 8) {
                        Text(row.key)
                            .font(.system(size: 11, weight: .medium, design: .monospaced))
                            .foregroundColor(Color(nsColor: .secondaryLabelColor))
                            .frame(minWidth: 80, alignment: .trailing)
                        Text(row.value)
                            .font(.system(size: 11, weight: .regular, design: .monospaced))
                            .foregroundColor(Color(nsColor: .labelColor))
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .padding(.vertical, 2)
                    .padding(.horizontal, 8)
                }
            }
        }
    }

    // MARK: - JSON helpers

    private struct JsonRow { let key: String; let value: String }

    private func jsonRows(from value: JSONValue) -> [JsonRow] {
        switch value {
        case .object(let dict):
            return dict.map { k, v in JsonRow(key: k, value: jsonString(v)) }
                       .sorted { $0.key < $1.key }
        case .array(let arr):
            return arr.enumerated().map { i, v in JsonRow(key: "\(i)", value: jsonString(v)) }
        default:
            return [JsonRow(key: "value", value: jsonString(value))]
        }
    }

    private func jsonString(_ value: JSONValue) -> String {
        switch value {
        case .string(let s): return s
        case .bool(let b):   return b ? "true" : "false"
        case .int(let i):    return "\(i)"
        case .double(let d): return "\(d)"
        case .null:          return "null"
        case .array(let arr):
            return "[\(arr.map { jsonString($0) }.joined(separator: ", "))]"
        case .object(let dict):
            let pairs = dict.map { "\($0.key): \(jsonString($0.value))" }.joined(separator: ", ")
            return "{\(pairs)}"
        }
    }
}
