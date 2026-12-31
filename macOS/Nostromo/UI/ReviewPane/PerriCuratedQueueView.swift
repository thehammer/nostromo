import SwiftUI
import NostromoKit

/// The Perri pane's curated queue: the header line, one expanded Needs you list, and the daemon's other
/// groups collapsed with their counts, in a fixed order. The app never re-groups: a row sits where the
/// daemon's `group` puts it (and one with no group this build knows sits in Needs you). Nothing here
/// changes a pull request on GitHub: the only writes are the queue's own notes.
struct PerriCuratedQueueView: View {
    let content: PerriQueueContent
    /// The side-pane controls; nil outside a Perri focus.
    let actions: PerriRowActions?
    let queue: PerriQueueActions
    var reviewing: ReviewingPR? = nil
    var isMarked: (PrListItemModel) -> Bool = { _ in false }
    var isPerriFocus: Bool = true
    /// Perri's review card and decisions (`perri_decisions_v1`, `perri_run_v1`); nil outside the Perri focus. It
    /// draws nothing until the daemon has advertised one of the two.
    var perriDecisions: PerriDecisionsStore? = nil
    /// Auto mode on this Mac: its row heads the same section.
    var perriAuto: PerriAutoStore? = nil
    let onLoadPR: (String, Int) -> Void
    let openExternalURL: (URL) -> Void

    @StateObject private var groups: PerriGroupOpenModel
    @State private var sheet: Sheet?
    @State private var actionError: String?
    @State private var importNotice: String?

    private enum Sheet: Identifiable {
        case act(PerriQueueActionTarget)
        case history(repo: String, number: Int, title: String)

        var id: String {
            switch self {
            case .act(let target):                  return target.id
            case .history(let repo, let number, _): return "history:\(repo)#\(number)"
            }
        }
    }

    init(content: PerriQueueContent, actions: PerriRowActions?, queue: PerriQueueActions,
         reviewing: ReviewingPR? = nil, isMarked: @escaping (PrListItemModel) -> Bool = { _ in false },
         isPerriFocus: Bool = true, perriDecisions: PerriDecisionsStore? = nil, perriAuto: PerriAutoStore? = nil,
         onLoadPR: @escaping (String, Int) -> Void, openExternalURL: @escaping (URL) -> Void) {
        self.content = content
        self.actions = actions
        self.queue = queue
        self.reviewing = reviewing
        self.isMarked = isMarked
        self.isPerriFocus = isPerriFocus
        self.perriDecisions = perriDecisions
        self.perriAuto = perriAuto
        self.onLoadPR = onLoadPR
        self.openExternalURL = openExternalURL
        _groups = StateObject(wrappedValue: PerriGroupOpenModel(defaults: queue.defaults))
    }

    private var layout: PerriQueueLayout { PerriQueueLayout(items: content.items) }
    private var store: PerriQueueStore { content.info.store }

    var body: some View {
        let layout = self.layout
        let now = queue.now(), zone = queue.zone()
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0) {
                if let perriDecisions {
                    // The queue the run reviews: what needs the operator and what is ready for a decision.
                    PerriDecisionsSection(
                        store: perriDecisions, autoStore: perriAuto,
                        queueWaiting: content.info.curation.counts.needsYou + content.info.curation.counts.bumpsReady)
                }
                if let importNotice { importBanner(importNotice) }
                if let actionError { errorBanner(actionError) }
                if let actions, let reviewing,
                   !content.items.contains(where: { $0.repo == reviewing.repo && $0.number == reviewing.number }) {
                    PerriReviewingRow(
                        reviewing: reviewing, actions: actions,
                        tickets: AppStore.shared.perriQueue
                            .first { $0.repo == reviewing.repo && $0.number == reviewing.number }?.tickets ?? [])
                        .padding(.horizontal, 8)
                }
                header
                needsYou(layout.rows(in: .needsYou), now: now, zone: zone)
                ForEach(layout.blocks.filter { $0.section.isCollapsible }) { block in
                    collapsibleSection(block.section, rows: block.rows, now: now, zone: zone)
                }
                if groups.hasClosed(among: layout.blocks.map(\.section).filter(\.isCollapsible)) {
                    Button("Show all hidden") { groups.showAllHidden() }
                        .buttonStyle(.link)
                        .font(.caption)
                        .padding(.horizontal, 10).padding(.vertical, 6)
                }
                if store == .off {
                    Text(PerriQueueActionPolicy.workMacFooter)
                        .font(.caption).foregroundStyle(.secondary)
                        .padding(.horizontal, 10).padding(.vertical, 6)
                }
            }
            .padding(.vertical, 4)
        }
        .onAppear(perform: noticeIfPending)
        .onChange(of: content.info.curation.importNotice) { _, _ in noticeIfPending() }
        .sheet(item: $sheet) { sheet in
            switch sheet {
            case .act(let target):
                PerriQueueActionSheet(target: target, queue: queue) { self.sheet = nil }
            case .history(let repo, let number, let title):
                PerriQueueHistorySheet(repo: repo, number: number, title: title, queue: queue) { self.sheet = nil }
            }
        }
    }

    // MARK: Header and sections

    private var header: some View {
        let curation = content.info.curation
        return Text(PerriQueueWording.headerLine(curation.counts))
            .font(.system(size: 11, weight: .medium))
            .foregroundStyle(.secondary)
            .padding(.horizontal, 10).padding(.vertical, 4)
            .help("Revision \(curation.revision)")
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(
                PerriQueueWording.headerSpoken(curation.counts, revision: curation.revision)
                    + " Revision \(curation.revision).")
            .accessibilityAddTraits(.isHeader)
    }

    @ViewBuilder
    private func needsYou(_ rows: [PrListItemModel], now: Date, zone: TimeZone) -> some View {
        sectionTitle(.needsYou, count: rows.count)
        if rows.isEmpty {
            Text(PerriQueueSection.emptyNeedsYou)
                .font(.system(size: 11)).foregroundStyle(.secondary)
                .padding(.horizontal, 10).padding(.vertical, 6)
        } else {
            ForEach(rows, id: \.bucketScopedId) { item in
                row(item, now: now, zone: zone)
            }
        }
    }

    @ViewBuilder
    private func collapsibleSection(_ section: PerriQueueSection, rows: [PrListItemModel], now: Date, zone: TimeZone) -> some View {
        let open = groups.isOpen(section)
        Button { groups.toggle(section) } label: {
            HStack(spacing: 4) {
                Image(systemName: open ? "chevron.down" : "chevron.right").font(.system(size: 8, weight: .semibold))
                Text("\(section.title)  \(rows.count)")
                Spacer()
            }
            .font(.system(size: 9, weight: .semibold))
            .foregroundColor(Color(nsColor: .tertiaryLabelColor))
            .padding(.horizontal, 10).padding(.vertical, 3)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(section.spokenHeader(count: rows.count, open: open))
        .accessibilityAddTraits(.isHeader)
        if open {
            ForEach(rows, id: \.bucketScopedId) { item in
                row(item, now: now, zone: zone)
            }
        }
    }

    private func sectionTitle(_ section: PerriQueueSection, count: Int) -> some View {
        HStack {
            Text("\(section.title)  \(count)")
                .font(.system(size: 9, weight: .semibold))
                .foregroundColor(Color(nsColor: .tertiaryLabelColor))
            Spacer()
        }
        .padding(.horizontal, 10).padding(.vertical, 3)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(section.spokenHeader(count: count, open: true))
        .accessibilityAddTraits(.isHeader)
    }

    // MARK: Rows

    private func row(_ item: PrListItemModel, now: Date, zone: TimeZone) -> some View {
        let text = PerriQueueRowText(item, now: now, zone: zone)
        let all = PerriQueueActionPolicy.actions(in: text.section, store: store)
        let writes = PerriQueueActionPolicy.writes(in: text.section, store: store)
        return PerriCuratedRow(
            item: item, text: text, marked: isMarked(item),
            actions: actions ?? PerriRowActions(openConversation: { _, _ in }, openDiff: { _, _ in }),
            hoverActions: writes, allActions: all,
            onLoad: { onLoadPR(item.repo, item.number) },
            onAction: { perform($0, on: item) })
        .contextMenu { menu(for: item, actions: all) }
        .padding(.horizontal, 8)
    }

    @ViewBuilder
    private func menu(for item: PrListItemModel, actions all: [PerriQueueAction]) -> some View {
        ForEach(Array(all.enumerated()), id: \.offset) { _, action in
            Button(PerriQueueWording.actionName(action)) { perform(action, on: item) }
        }
        Divider()
        if let rowActions = actions {
            Button("Open Conversation in Side Pane") { rowActions.openConversation(item.repo, item.number) }
            Button("Open Diff in Side Pane") { rowActions.openDiff(item.repo, item.number) }
        }
        if let url = Self.gitHubURL(item) {
            Button("Open on GitHub") { openExternalURL(url) }
            Button("Copy link") { queue.copyLink(url.absoluteString) }
        }
    }

    /// The row's own `https://github.com/` URL, else the one its repository and number make.
    static func gitHubURL(_ item: PrListItemModel) -> URL? {
        let link = item.url.hasPrefix("https://github.com/")
            ? item.url.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            : "https://github.com/\(item.repo)/pull/\(item.number)"
        return URL(string: link)
    }

    private func perform(_ action: PerriQueueAction, on item: PrListItemModel) {
        switch action {
        case .deferPR:
            sheet = .act(PerriQueueActionTarget(repo: item.repo, number: item.number, title: item.title, kind: .deferPR))
        case .ignore:
            sheet = .act(PerriQueueActionTarget(repo: item.repo, number: item.number, title: item.title, kind: .ignore))
        case .hold:
            sheet = .act(PerriQueueActionTarget(repo: item.repo, number: item.number, title: item.title, kind: .hold))
        case .history:
            sheet = .history(repo: item.repo, number: item.number, title: item.title)
        case .showInNeedsYou:
            actionError = nil
            let msg = ClientPerriQueueAct(requestId: UUID().uuidString, op: .unhide, repo: item.repo, number: item.number)
            queue.act(msg) { outcome in
                if case .refused(let code) = outcome {
                    actionError = PerriQueueErrorWording.message(code, primary: queue.primaryName)
                }
            }
        }
    }

    // MARK: Banners

    private func importBanner(_ text: String) -> some View {
        HStack {
            Text(text).font(.caption)
            Spacer()
            Button("OK") { importNotice = nil }.buttonStyle(.link).font(.caption)
        }
        .padding(8)
        .background(Color.accentColor.opacity(0.12))
        .clipShape(RoundedRectangle(cornerRadius: 4))
        .padding(.horizontal, 8).padding(.bottom, 4)
    }

    private func errorBanner(_ text: String) -> some View {
        HStack {
            Text(text).font(.caption).foregroundColor(.red)
            Spacer()
            Button("Dismiss") { actionError = nil }.buttonStyle(.link).font(.caption)
        }
        .padding(8)
        .padding(.horizontal, 8)
    }

    private func noticeIfPending() {
        guard let notice = content.info.curation.importNotice,
              let text = PerriImportNoticePolicy.pending(notice, defaults: queue.defaults) else { return }
        importNotice = text
        PerriImportNoticePolicy.markShown(notice, defaults: queue.defaults)
    }
}
