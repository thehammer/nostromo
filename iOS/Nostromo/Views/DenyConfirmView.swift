// Nostromo iOS — DenyConfirmView.swift
//
// What an approval notification's "Deny" action opens (N1): the requests of that session this phone was
// offered, drawn read-only, and ONE button that denies them all. Nothing is signed until that button and a
// fresh Face ID; the notification action itself only presents this screen. There is no Allow control here:
// the screen draws `ApprovalCardView` in its read-only mode (no buttons at all) and the model it drives has
// no Allow method.
//
// The state is `DenyAllModel` (Kit); this view resolves the session through the same route a tapped approval
// takes, attaches the chat store for its cards, and draws.

import SwiftUI
import UserNotifications
import Combine
import NostromoKit

struct DenyConfirmView: View {
    let payload: PushPayload

    @EnvironmentObject private var session: AppSession
    @EnvironmentObject private var store: DaemonStore
    @Environment(\.dismiss) private var dismiss
    @StateObject private var holder = DenyAllHolder()

    var body: some View {
        NavigationStack {
            Group {
                if let model = holder.model {
                    DenyConfirmContent(model: model, actions: holder.actions, dismiss: { dismiss() })
                } else {
                    ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
            .navigationTitle("Deny")
            .navigationBarTitleDisplayMode(.inline)
        }
        .task { await holder.start(payload: payload, session: session, store: store) }
        .onDisappear { holder.stop() }
        .interactiveDismissDisabled(holder.model?.phase == .denying)
    }
}

/// Creates the model once the session is known, and feeds it the cards the chat store holds.
@MainActor
private final class DenyAllHolder: ObservableObject {
    @Published private(set) var model: DenyAllModel?
    private(set) var actions: HostedChatActions?
    private var chat: HostedChatStore?
    private var feed: AnyCancellable?
    private var forward: AnyCancellable?
    private var stopped = false

    func start(payload: PushPayload, session: AppSession, store: DaemonStore) async {
        guard model == nil, !stopped else { return }
        let model = DenyAllModel(payload: payload, deviceName: store.deviceActStore.deviceName,
                                 poster: NotificationCenterDenyPoster(),
                                 isConnected: { [weak store] in store?.connectionState == .connected })
        self.model = model
        forward = model.objectWillChange.sink { [weak self] _ in self?.objectWillChange.send() }
        // Only the session the primary named for THIS item; never the tap's single-session guess.
        let target = await session.resolveDenyTarget(payload)
        // The screen went away while this resolved: open nothing (it would never be closed).
        guard !stopped, !Task.isCancelled else { return }
        switch target {
        case .session(let host, let tag):
            let chat = store.hostedChatStore(host: host, tag: tag)
            let actions = store.hostedChatActions(host: host, tag: tag)
            self.chat = chat
            self.actions = actions
            chat.open()
            model.use(backend: actions)
            feed = Publishers.CombineLatest(chat.$approvalCards, chat.$approvalsGate)
                .receive(on: RunLoop.main)
                .sink { [weak chat, weak model] _, gate in
                    guard let chat, let model else { return }
                    model.offer(cards: chat.waitingApprovalCards.map {
                        ApprovalCardModel(card: $0, gate: gate, host: chat.host)
                    })
                }
        case .ended(let ended):
            model.refuse(ended: ended)
        case .failed(let failure):
            model.refuse(failure)
        case .awaiting:
            model.refuse(.unresolved)
        }
    }

    func stop() {
        stopped = true
        feed?.cancel()
        chat?.close()
        chat = nil
        model?.stop()
    }
}

struct DenyConfirmContent: View {
    @ObservedObject var model: DenyAllModel
    let actions: HostedChatActions?
    let dismiss: () -> Void

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                Text("Deny \(model.cards.count == 1 ? "this request" : "these requests") on \(model.host)?")
                    .font(.headline)
                switch model.phase {
                case .looking:
                    Label("Looking for the request…", systemImage: "hourglass")
                        .foregroundStyle(.secondary)
                case .ready, .denying:
                    cardList
                    Text("Nothing is sent until you press the button and pass Face ID.")
                        .font(.footnote).foregroundStyle(.secondary)
                    Button(role: .destructive) { model.confirm() } label: {
                        Text(model.cards.count == 1 ? "Deny request" : "Deny \(model.cards.count) requests")
                            .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(model.phase == .denying)
                    Button("Cancel", role: .cancel) { dismiss() }
                        .frame(maxWidth: .infinity)
                        .disabled(model.phase == .denying)
                case .finished:
                    if let line = model.statusLine {
                        Text(line).font(.title3.weight(.semibold))
                    }
                    cardList
                    Button("Done") { dismiss() }
                        .buttonStyle(.borderedProminent)
                        .frame(maxWidth: .infinity)
                }
            }
            .padding()
        }
    }

    @ViewBuilder private var cardList: some View {
        if let actions {
            ForEach(Array(model.cards.enumerated()), id: \.element.card.cardId) { index, card in
                VStack(alignment: .leading, spacing: 6) {
                    ApprovalCardView(model: card, actions: actions, readOnly: true,
                                     position: model.cards.count > 1 ? "\(index + 1) of \(model.cards.count)" : nil)
                    if let line = model.resultLine(forCard: card.card.cardId) {
                        Text(line).font(.subheadline.weight(.semibold))
                    }
                }
            }
        }
    }
}

/// Posts the Deny outcome as a local notification with no actions, and, for a success, replaces the delivered
/// original in its thread. Nothing here is retried.
@MainActor
final class NotificationCenterDenyPoster: DenyNoticePoster {
    func post(_ notice: DenyNotice) {
        Task { await add(notice, thread: nil) }
    }

    func replaceDelivered(item: String, with notice: DenyNotice) {
        Task {
            let center = UNUserNotificationCenter.current()
            let originals = await center.deliveredNotifications().filter {
                PushPayload.parse(userInfo: $0.request.content.userInfo)?.item == item
            }
            center.removeDeliveredNotifications(withIdentifiers: originals.map(\.request.identifier))
            await add(notice, thread: originals.first?.request.content.threadIdentifier)
        }
    }

    private func add(_ notice: DenyNotice, thread: String?) async {
        let content = UNMutableNotificationContent()
        content.title = notice.title
        content.body = notice.body
        if let thread { content.threadIdentifier = thread }
        // No category: a notice has no actions. No trigger: delivered at once.
        try? await UNUserNotificationCenter.current()
            .add(UNNotificationRequest(identifier: UUID().uuidString, content: content, trigger: nil))
    }
}
