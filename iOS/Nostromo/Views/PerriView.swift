// Nostromo iOS — PerriView.swift
//
// Perri PR review queue tab.  Shows the PR review queue (top) and the
// current-PR detail (below), driven by the daemon's `perri_state` broadcast
// via `DaemonStore.perriQueue` and `DaemonStore.perriCurrentPr`.
//
// `perriCurrentPr` is per-focus (W7/W8) — this tab is the built-in "perri"
// focus's own global view (not a per-focus DynamicFocusView), so it reads
// that one focus's entry (`store.perriCurrentPr(for: "perri")`) rather than
// picking one arbitrarily out of the per-tag dictionary. Redesigning this
// tab for isolation (e.g. so it shows every focus's PR) is a separate
// question the W8 plan explicitly leaves alone (D8).
//
// Modelled after MotherQueueView.

import SwiftUI
import UIKit
import NostromoKit

struct PerriView: View {
    @EnvironmentObject var store: DaemonStore
    @EnvironmentObject private var session: AppSession

    /// The built-in Perri focus's session tag — this tab's one, hardcoded
    /// identity (D8). See this file's top doc comment for why.
    private static let builtInTag = "perri"

    /// Staged pending approval — set on first swipe tap; cleared on cancel or
    /// after the confirmation's "Approve" button fires the actual request.
    /// Nothing is sent to GitHub until the user confirms.
    @State private var pendingApproval: PrQueueItem?

    /// The Defer, Ignore or Hold sheet's target. Named so the sheet is registered with the app covers.
    @State private var actionTarget: PerriQueueActionTarget?

    /// The decision whose drafted review is being read.
    @State private var reading: DecisionRef?

    /// The rules being read before Perri's auto mode is turned on, or kept on.
    @State private var autoSheet: PerriAutoSheetModel?

    /// The last change that did not happen, in words (shown in place at the top of the list).
    @State private var notice: String?

    /// Which collapsed blocks are open, remembered on this device.
    @StateObject private var openGroups = PerriOpenGroups()

    var body: some View {
        let hosted = store.perriSections(primaryName: HostNames.primary)
        let cardHosts = store.perriReviewCardHosts(primaryName: HostNames.primary)
        let autoHosts = store.perriAutoHosts(primaryName: HostNames.primary)
        let showsPrimary = store.showsPrimary(primaryName: HostNames.primary)
        let primaryHasContent = showsPrimary
            && !(store.perriPrimaryRows.isEmpty && store.perriCurrentPr(for: Self.builtInTag) == nil)
        Group {
            if !store.connected && !store.hasLastKnownContent {
                disconnectedView
            } else if !primaryHasContent && hosted.isEmpty && cardHosts.isEmpty && autoHosts.isEmpty {
                emptyView
            } else {
                ScrollViewReader { proxy in
                    contentList(hosted: hosted, cardHosts: cardHosts, autoHosts: autoHosts,
                                showsPrimary: primaryHasContent)
                        .task(id: session.perriDecisionRequested?.id) { await scrollToRequestedDecision(proxy) }
                }
            }
        }
        .animation(.easeInOut(duration: 0.25), value: store.connected)
        .animation(.easeInOut(duration: 0.25), value: store.perriQueue.count)
        .reportsScreen(VisibleScreen.perri(
            satellites: Set(hosted.map(\.host.name)).union(cardHosts)
                .union(autoHosts.filter { !store.perriAutoIsPrimary(host: $0) }),
            primaryHasContent: primaryHasContent || autoHosts.contains(where: store.perriAutoIsPrimary)))
        .toolbar { ToolbarItem(placement: .topBarLeading) { HostScopePicker() } }
        .safeAreaInset(edge: .top, spacing: 0) {
            MissedUpdatesBanner(topics: MissedUpdatesNotice.perriTopics)
        }
        // Confirmation gate — nothing reaches GitHub until the user taps "Approve" here.
        .confirmationDialog(
            pendingApproval.map { "Approve PR #\($0.number) in \($0.repo)?" } ?? "",
            isPresented: Binding(
                get:  { pendingApproval != nil },
                set:  { if !$0 { pendingApproval = nil } }
            ),
            titleVisibility: .visible
        ) {
            if let item = pendingApproval {
                Button("Approve") {
                    store.perriApprove(number: item.number, repo: item.repo)
                    pendingApproval = nil
                }
            }
            Button("Cancel", role: .cancel) {
                pendingApproval = nil
            }
        } message: {
            Text("The approval will be posted to GitHub. The PR will leave the queue once the index catches up.")
        }
        .appCover(pendingApproval != nil)
        // The reason sheet of Defer…, Ignore… and Hold….
        .sheet(item: $actionTarget) { target in
            PerriQueueActionSheet(target: target) { actionTarget = nil }
        }
        .appCover(actionTarget != nil)
        // The review Perri drafted, read before it is posted. Its text goes when the sheet does.
        .fullScreenCover(item: $reading, onDismiss: { store.perriAnswerStore.closeReview() }) { ref in
            PerriReviewSheet(ref: ref, answers: store.perriAnswerStore, act: store.deviceActStore) { reading = nil }
                .environmentObject(store)
        }
        .appCover(reading != nil)
        // The rules of auto mode, read before it is turned on. Its button is the only thing that asks for it.
        .sheet(item: $autoSheet) { sheet in
            PerriAutoModeSheet(sheet: sheet, auto: store.perriAutoStore) { autoSheet = nil }
        }
        .appCover(autoSheet != nil)
        .onChange(of: session.dismissSheetsTick) { _, _ in
            reading = nil
            autoSheet = nil
        }
        // The store took the text away (Act withdrawn, un-paired): there is nothing left to show.
        .onReceive(store.perriAnswerStore.$review) { if $0 == nil { reading = nil } }
    }

    private func read(_ ref: DecisionRef) {
        guard let host = ref.host else { return }
        store.perriAnswerStore.openReview(host: host, decisionId: ref.requestId)
        reading = ref
    }

    // MARK: - A satellite's queue (read-only)

    // How a satellite's rows reach the list. A satellite's own content is only displayed: nothing in this
    // part of the file changes state. A row of a personal Mac that offers Defer, Ignore or Hold does it
    // below, signed here and sent to the primary, which owns the states.

    /// One Mac's block of the list: its header line and its rows.
    private struct HostBlock: Identifiable {
        let id: String
        let title: String?
        let counts: QueueCounts
        let revision: Int
        let mirrorNotice: String?
        let rows: [QueueEntry]
        /// A work Mac's queue, or one that says nothing about its store: never written to.
        let isReadOnly: Bool
        let isPrimary: Bool
        let isLastKnown: Bool
        let footer: String?
    }

    /// One PR row, from the primary or a satellite.
    private struct QueueEntry: Identifiable {
        let id: String
        let item: PrQueueItem
        let url: URL?
        let isPrimary: Bool
        var section: PerriQueueSection { PerriQueueSection.of(item.group) }

        /// SwiftUI row identity only: the PR and the block it is filed in, so a PR that moves between blocks
        /// is a new row, not an old one recycled with the previous block's chip. (The legacy name is pinned
        /// by `PaneContentViewForEachIdentityTests`.)
        var bucketScopedId: String { "\(id)#\(section.rawValue)" }
    }

    private func blocks(hosted: [PerriHostSection], showsPrimary: Bool) -> [HostBlock] {
        let scope = store.displayScope(primaryName: HostNames.primary)
        // Each Mac's name heads its block once another Mac is on the list or the scope is a group.
        let named = showsPrimary ? (!hosted.isEmpty || !scope.isSingleHost) : (hosted.count > 1 || !scope.isSingleHost)
        var out: [HostBlock] = []
        if showsPrimary, !store.perriPrimaryRows.isEmpty {
            let rows = store.perriPrimaryRows.map {
                QueueEntry(id: "\(HostNames.primary)|\($0.id)", item: $0,
                           url: HostedPerri.isPseudonymousRepo($0.repo) ? nil : HostedPerri.httpsURL($0.url),
                           isPrimary: true)
            }
            out.append(HostBlock(
                id: HostNames.primary, title: named ? HostNames.primary : nil,
                counts: store.perriCuration?.counts ?? QueueCounts.of(store.perriPrimaryRows),
                revision: store.perriCuration?.revision ?? 0,
                mirrorNotice: PerriQueueNotices.mirror(store.perriCuration?.mirror),
                rows: rows, isReadOnly: store.perriCuration?.store == .off, isPrimary: true,
                isLastKnown: false, footer: nil))
        }
        for section in hosted {
            let rows = section.rows.map {
                QueueEntry(id: $0.id, item: $0.item, url: $0.url, isPrimary: false)
            }
            out.append(HostBlock(
                id: section.id, title: named ? section.host.name : nil,
                counts: section.curation?.counts ?? QueueCounts.of(section.rows.map(\.item)),
                revision: section.curation?.revision ?? 0,
                mirrorNotice: PerriQueueNotices.mirror(section.curation?.mirror),
                rows: rows, isReadOnly: section.isReadOnly, isPrimary: false,
                isLastKnown: section.isLastKnown,
                footer: [section.lastKnownLabel,
                         section.isReadOnly ? PerriQueueActionPolicy.workMacFooter : nil]
                    .compactMap { $0 }.joined(separator: "\n").nilIfEmpty))
        }
        return out
    }

    private func contentList(hosted: [PerriHostSection], cardHosts: [String], autoHosts: [String],
                             showsPrimary: Bool) -> some View {
        let now = Date()
        let zone = TimeZone.current
        let blocks = blocks(hosted: hosted, showsPrimary: showsPrimary)
        let returnHost = cardHosts.first { store.perriDecisionCards(host: $0).contains { !$0.buttons.isEmpty } }
        return List {
            if let notice {
                Section {
                    HStack {
                        Text(notice).font(.callout).foregroundStyle(.red)
                        Spacer()
                        Button("Dismiss") { self.notice = nil }.font(.callout)
                    }
                    .accessibilityElement(children: .contain)
                }
            }

            // A Mac's review card heads its block; a Mac with a card and no rows comes after the blocks. Auto
            // mode's line is in its Mac's block, or on its own for a Mac with no rows.
            ForEach(blocks) { block in
                if !block.isPrimary, cardHosts.contains(block.id) {
                    cardSection(host: block.id, takesReturn: block.id == returnHost)
                }
                blockSections(block, autoHost: autoHosts.first { blockId(ofAutoHost: $0) == block.id },
                              now: now, zone: zone)
            }
            ForEach(cardHosts.filter { host in !blocks.contains { !$0.isPrimary && $0.id == host } }, id: \.self) {
                cardSection(host: $0, takesReturn: $0 == returnHost)
            }
            ForEach(autoHosts.filter { host in !blocks.contains { $0.id == blockId(ofAutoHost: host) } },
                    id: \.self) { host in
                Section { autoLine(host: host) } header: { Text(blockId(ofAutoHost: host)) }
            }

            if showsPrimary, let pr = store.perriCurrentPr(for: Self.builtInTag) {
                currentPrSection(pr)
            }
        }
        .listStyle(.insetGrouped)
    }

    /// The block a Mac's auto line belongs to: the primary's block goes by the name this phone gives it.
    private func blockId(ofAutoHost host: String) -> String {
        store.perriAutoIsPrimary(host: host) ? HostNames.primary : host
    }

    private func autoLine(host: String) -> some View {
        PerriAutoLineView(host: host, auto: store.perriAutoStore, act: store.deviceActStore) { autoSheet = $0 }
    }

    /// A decision's row in the Queue tab was tapped: shows its card.
    private func scrollToRequestedDecision(_ proxy: ScrollViewProxy) async {
        guard let asked = session.perriDecisionRequested else { return }
        // A finished one is folded away: open its group first.
        if let host = asked.host,
           store.perriDecisionCards(host: host).contains(where: { $0.ref.id == asked.id && $0.isDone }) {
            session.perriDoneOpen.insert(host)
        }
        // The tab may have just appeared: the list needs a moment before it can scroll.
        try? await Task.sleep(for: .milliseconds(100))
        guard !Task.isCancelled else { return }
        withAnimation { proxy.scrollTo(asked.id, anchor: .top) }
        session.perriDecisionRequested = nil
    }

    /// A Mac's review card, then the decisions its reviews came to.
    @ViewBuilder
    private func cardSection(host: String, takesReturn: Bool) -> some View {
        Section {
            PerriReviewCardView(host: host, starts: store.perriStartStore, act: store.deviceActStore)
        }
        PerriDecisionSections(host: host, answers: store.perriAnswerStore, act: store.deviceActStore,
                              takesReturn: takesReturn, onRead: read)
    }

    // MARK: - One Mac's queue

    @ViewBuilder
    private func blockSections(_ block: HostBlock, autoHost: String?, now: Date, zone: TimeZone) -> some View {
        Section {
            headerView(block)
            if let autoHost { autoLine(host: autoHost) }
        } header: {
            if let title = block.title { Text(title) }
        }

        // Needs you is a normal section, with its own words when empty.
        let needsYou = block.rows.filter { $0.section == .needsYou }
        Section {
            if needsYou.isEmpty {
                Text(PerriQueueSection.emptyNeedsYou).foregroundStyle(.secondary)
            }
            ForEach(needsYou, id: \.bucketScopedId) { row in
                rowView(row, block: block, now: now, zone: zone)
            }
        } header: {
            Text(PerriQueueSection.needsYou.title)
        }

        // Every other group is collapsed until opened; what is open is remembered on this device.
        ForEach(PerriQueueSection.order.filter { $0.isCollapsible }, id: \.self) { section in
            let rows = block.rows.filter { $0.section == section }
            if !rows.isEmpty {
                Section {
                    DisclosureGroup(isExpanded: openGroups.binding(for: section)) {
                        ForEach(rows, id: \.bucketScopedId) { row in
                            rowView(row, block: block, now: now, zone: zone)
                        }
                    } label: {
                        Text(section.headingWithCount(rows.count))
                            .font(.headline)
                            .accessibilityLabel(section.spokenHeader(
                                count: rows.count, open: openGroups.isOpen(section)))
                    }
                }
            }
        }

        if let footer = block.footer {
            Section { EmptyView() } footer: { Text(footer) }
        }
    }

    /// The header line, wrapped on the phone and read as one sentence.
    private func headerView(_ block: HostBlock) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(PerriQueueWording.headerLine(block.counts))
                .font(.subheadline.weight(.semibold))
                .fixedSize(horizontal: false, vertical: true)
            if let notice = block.mirrorNotice {
                Text(notice).font(.caption).foregroundStyle(.secondary)
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(
            PerriQueueWording.headerSpoken(block.counts, revision: block.revision)
                + (block.mirrorNotice.map { " \($0)." } ?? ""))
    }

    // MARK: - Queue section

    // A row, and what it offers.

    /// What a row offers to write: never on a work Mac's rows, never without the primary taking it.
    private func writes(for row: QueueEntry, in block: HostBlock) -> [PerriQueueAction] {
        guard !block.isReadOnly, store.perriQueueActionsAvailable else { return [] }
        return PerriQueueActionPolicy.writes(in: row.section, store: .home)
    }

    @ViewBuilder
    private func rowView(_ row: QueueEntry, block: HostBlock, now: Date, zone: TimeZone) -> some View {
        let text = PerriQueueRowText(row.item, now: now, zone: zone)
        let writes = writes(for: row, in: block)
        // Approve stays on the primary's Needs you rows alone, and behind `canMutate`, as before.
        let approvable = row.isPrimary && row.section == .needsYou && store.canMutate
        let canLoad = row.isPrimary && store.canMutate
        PerriQueueRowContent(text: text, ciState: row.item.ciState)
            .contentShape(Rectangle())
            .onTapGesture { if canLoad { store.perriLoadPr(number: row.item.number, repo: row.item.repo) } }
            .opacity(block.isLastKnown ? 0.55 : 1)
            .hoverEffect()
            .swipeActions(edge: .trailing, allowsFullSwipe: false) {
                if store.canMutate && approvable {
                    Button {
                        // First tap only stages the approval — confirmation
                        // dialog fires before anything is sent to GitHub.
                        pendingApproval = row.item
                    } label: {
                        Label("Approve", systemImage: "checkmark.seal.fill")
                    }
                    .tint(.green)
                }
                ForEach(writes, id: \.self) { action in
                    Button { perform(action, on: row) } label: {
                        Label(PerriQueueWording.actionName(action), systemImage: icon(action))
                    }
                    .tint(tint(action))
                }
            }
            .contextMenu {
                ForEach(writes, id: \.self) { action in
                    Button { perform(action, on: row) } label: {
                        Label(PerriQueueWording.actionName(action), systemImage: icon(action))
                    }
                }
                if let url = row.url {
                    Link(destination: url) { Label("Open on GitHub", systemImage: "safari") }
                    Button { PerriLinkCopy.copyLink(url) } label: {
                        Label("Copy link", systemImage: "doc.on.doc")
                    }
                }
            }
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(text.spoken)
            .accessibilityAddTraits(canLoad ? .isButton : [])
            .accessibilityActions {
                if approvable {
                    Button("Approve") { pendingApproval = row.item }
                }
                ForEach(writes, id: \.self) { action in
                    Button(PerriQueueWording.actionName(action)) { perform(action, on: row) }
                }
                if let url = row.url {
                    Button("Copy link") { PerriLinkCopy.copyLink(url) }
                }
            }
    }

    private func perform(_ action: PerriQueueAction, on row: QueueEntry) {
        let item = row.item
        switch action {
        case .deferPR:
            actionTarget = PerriQueueActionTarget(repo: item.repo, number: item.number, title: item.title, kind: .deferPR)
        case .ignore:
            actionTarget = PerriQueueActionTarget(repo: item.repo, number: item.number, title: item.title, kind: .ignore)
        case .hold:
            actionTarget = PerriQueueActionTarget(repo: item.repo, number: item.number, title: item.title, kind: .hold)
        case .showInNeedsYou:
            notice = nil
            Task { @MainActor in
                let outcome = await store.perriQueueAct(op: .unhide, repo: item.repo, number: item.number)
                if case .failed(let words) = outcome { notice = words }
            }
        case .history:
            // The daemon's history verb is for the operator app only: not offered on this device.
            break
        }
    }

    private func icon(_ action: PerriQueueAction) -> String {
        switch action {
        case .deferPR:        return "clock"
        case .ignore:         return "eye.slash"
        case .hold:           return "pause.circle"
        case .showInNeedsYou: return "arrow.up.circle"
        case .history:        return "clock.arrow.circlepath"
        }
    }

    private func tint(_ action: PerriQueueAction) -> Color {
        switch action {
        case .deferPR:        return .blue
        case .ignore:         return .gray
        case .hold:           return .orange
        case .showInNeedsYou: return .indigo
        case .history:        return .gray
        }
    }

    // MARK: - Current-PR section

    @ViewBuilder
    private func currentPrSection(_ pr: PrSnapshot) -> some View {
        Section("Current PR") {
            VStack(alignment: .leading, spacing: 8) {
                // Title + metadata
                Text(pr.title)
                    .font(.headline)
                    .lineLimit(3)

                Text("\(pr.repo) #\(pr.prNumber.map(String.init) ?? "?") • \(pr.author)")
                    .font(.caption)
                    .foregroundStyle(.secondary)

                // Diff stats
                HStack(spacing: 16) {
                    Label("+\(pr.additions)", systemImage: "plus.circle.fill")
                        .foregroundStyle(.green)
                        .font(.caption)
                    Label("-\(pr.deletions)", systemImage: "minus.circle.fill")
                        .foregroundStyle(.red)
                        .font(.caption)
                    Label("\(pr.changedFiles) files", systemImage: "doc.on.doc")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }

                // CI summary
                if !pr.ciChecks.isEmpty {
                    ciSummary(pr.ciChecks)
                }
            }
            .padding(.vertical, 4)

            // Diff or "too large" notice
            if pr.diffTooLarge {
                Text("Diff too large to display")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .italic()
            } else if !pr.diff.isEmpty {
                Text(pr.diff.prefix(4000))  // truncate; full syntax highlighting is out of scope
                    .font(.system(.caption2, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .lineLimit(60)
                    .textSelection(.enabled)
            }
        }
    }

    @ViewBuilder
    private func ciSummary(_ checks: [CiCheck]) -> some View {
        let passed  = checks.filter { $0.state == .success }.count
        let failed  = checks.filter { $0.state == .failure }.count
        let pending = checks.filter { $0.state == .pending }.count

        HStack(spacing: 12) {
            if passed > 0 {
                Label("\(passed) passed", systemImage: "checkmark.circle.fill")
                    .foregroundStyle(.green)
                    .font(.caption)
            }
            if pending > 0 {
                Label("\(pending) pending", systemImage: "clock.fill")
                    .foregroundStyle(.orange)
                    .font(.caption)
            }
            if failed > 0 {
                Label("\(failed) failed", systemImage: "xmark.circle.fill")
                    .foregroundStyle(.red)
                    .font(.caption)
            }
        }
    }

    // MARK: - Empty / disconnected views

    private var disconnectedView: some View {
        VStack(spacing: 16) {
            Image(systemName: "network.slash")
                .font(.system(size: 48))
                .foregroundStyle(.secondary)
            Text("Disconnected")
                .font(.title2.weight(.semibold))
            Text("Nostromo is trying to reconnect…")
                .font(.subheadline)
                .foregroundStyle(.secondary)
            ProgressView()
        }
        .padding()
    }

    private var emptyView: some View {
        VStack(spacing: 12) {
            Image(systemName: "tray")
                .font(.system(size: 48))
                .foregroundStyle(.secondary)
            Text("No PRs")
                .font(.title2.weight(.semibold))
            Text("Perri's review queue is empty.")
                .font(.subheadline)
                .foregroundStyle(.secondary)
        }
        .padding()
    }
}

// MARK: - A satellite's PR row

/// One PR in the Perri queue, as displayed (it changes nothing): a CI dot, the title, the repository and author, the reason chip in words, the
/// bump's size and ecosystem, and on a hidden row who parked it, when it comes back and the note.
private struct PerriQueueRowContent: View {
    let text: PerriQueueRowText
    let ciState: CiState

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            Circle()
                .fill(ciColor)
                .frame(width: 10, height: 10)
                .padding(.top, 6)
            VStack(alignment: .leading, spacing: 3) {
                Text(text.title).font(.headline).lineLimit(2)
                Text(text.subtitle).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                HStack(spacing: 6) {
                    Text(text.chip)
                        .font(.caption2)
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(Color.accentColor.opacity(0.15))
                        .foregroundStyle(Color.accentColor)
                        .clipShape(Capsule())
                    if let bump = text.bump {
                        Text(bump).font(.caption2).foregroundStyle(.secondary)
                    }
                }
                if let line = text.hiddenLine {
                    Text(line).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                }
                if let note = text.note {
                    Text(note).font(.caption).italic().foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            Spacer(minLength: 0)
        }
        .padding(.vertical, 4)
    }

    private var ciColor: Color {
        switch ciState {
        case .success: return .green
        case .pending: return .orange
        case .failure: return .red
        case .unknown: return .gray
        }
    }
}

// MARK: - Which blocks are open

/// Which collapsed blocks are open, remembered on this device (one `UserDefaults` key per block).
/// Every block starts closed.
private final class PerriOpenGroups: ObservableObject {
    static func key(_ section: PerriQueueSection) -> String { "perriQueue.group.open.\(section.rawValue)" }

    private let defaults: UserDefaults
    @Published private var open: Set<PerriQueueSection>

    init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
        open = Set(PerriQueueSection.order.filter { $0.isCollapsible && defaults.bool(forKey: Self.key($0)) })
    }

    func isOpen(_ section: PerriQueueSection) -> Bool { open.contains(section) }

    func binding(for section: PerriQueueSection) -> Binding<Bool> {
        Binding(
            get: { self.open.contains(section) },
            set: { isOpen in
                self.defaults.set(isOpen, forKey: Self.key(section))
                if isOpen { self.open.insert(section) } else { self.open.remove(section) }
            })
    }
}

private extension String {
    var nilIfEmpty: String? { isEmpty ? nil : self }
}

// MARK: - Preview

#Preview {
    NavigationStack {
        PerriView()
            .navigationTitle("Reviews")
            .environmentObject({
                let client = NetworkClient(host: "127.0.0.1", port: 47100)
                let store  = DaemonStore(client: client)
                return store
            }())
            .environmentObject(AppSession())
    }
}
