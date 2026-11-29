// Nostromo iOS — HostedChatView.swift
//
// A personal satellite's focus as a read-only chat: title, host badge, status line, and the
// conversation (user messages, replies, one expandable line per tool call, read-only question
// cards). Nothing here can write into the session; the footer says where to answer.
// The Kit's HostedChatStore owns attach, cache and refusals; this view only draws its state.

import SwiftUI
import NostromoKit

struct HostedChatView: View {
    let host: String
    let tag: String
    let label: String

    @EnvironmentObject private var store: DaemonStore
    @Environment(\.scenePhase) private var scenePhase
    /// The store this view draws. Resolved in the task below, never in `body`, so asking
    /// `DaemonStore` (which may retire the previous chat) cannot publish during a view update.
    @State private var chat: HostedChatStore?

    private struct TaskKey: Equatable {
        let host: String
        let tag: String
        let inBackground: Bool
    }

    var body: some View {
        Group {
            if let chat {
                HostedChatContent(chat: chat, host: host, tag: tag, label: label,
                                  hasPendingDecision: (store.hostedDecisions[host] ?? []).contains { $0.tag == tag })
                    // A new store (after a wipe or another window's chat) is a new view, so
                    // its scroll position and state start clean.
                    .id(ObjectIdentifier(chat))
            } else {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
                    .navigationTitle(label)
            }
        }
        // Opens the store identity it draws, and again for each replacement. Backgrounding
        // ends the task (closing the chat, which detaches); coming back re-opens it.
        .task(id: TaskKey(host: host, tag: tag, inBackground: scenePhase == .background)) {
            guard scenePhase != .background else { return }
            while !Task.isCancelled {
                let current = store.hostedChatStore(host: host, tag: tag)
                chat = current
                current.open()
                await current.waitUntilRetired()
                current.close()
                if Task.isCancelled { return }
                // Retired under us (a wipe, or another window's chat): take the current store.
                try? await Task.sleep(nanoseconds: 1_000_000_000)
            }
        }
    }
}

private struct HostedChatContent: View {
    @ObservedObject var chat: HostedChatStore
    let host: String
    let tag: String
    let label: String
    let hasPendingDecision: Bool

    @State private var atBottom = true
    private static let bottomID = "hosted-chat-bottom"

    var body: some View {
        Group {
            if chat.phase == .staysOnHost {
                staysCard
            } else if chat.phase == .loading && chat.turns.isEmpty {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                conversation
            }
        }
        .navigationTitle(label)
        .navigationBarTitleDisplayMode(.inline)
        .safeAreaInset(edge: .top, spacing: 0) { header }
        .safeAreaInset(edge: .bottom, spacing: 0) {
            Text(HostedChatCopy.answerOnHost(host))
                .font(.caption)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity)
                .padding(.vertical, 8)
                .background(.bar)
        }
    }

    // MARK: - Header

    private var header: some View {
        VStack(spacing: 6) {
            HStack(spacing: 8) {
                Text(host)
                    .font(.caption.weight(.semibold))
                    .padding(.horizontal, 8)
                    .padding(.vertical, 2)
                    .background(Capsule().fill(Color.secondary.opacity(0.18)))
                if chat.phase != .staysOnHost, !isNotCurrent,
                   let status = HostedChatStatus.statusText(state: chat.sessionState, turns: chat.turns,
                                                            hasPendingDecision: hasPendingDecision) {
                    Text(status)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .accessibilityAddTraits(.updatesFrequently)
                }
                Spacer(minLength: 0)
            }
            if case .notCurrent(let reason) = chat.phase {
                banner(reason)
            }
        }
        .padding(.horizontal)
        .padding(.vertical, 6)
        .frame(maxWidth: .infinity)
        .background(.bar)
    }

    private func banner(_ reason: HostedChatStore.NotCurrentReason) -> some View {
        HStack(alignment: .firstTextBaseline) {
            VStack(alignment: .leading, spacing: 2) {
                if let updated = chat.lastUpdated {
                    Text(HostedChatCopy.notCurrent(lastUpdated: updated)).font(.caption.weight(.semibold))
                }
                Text(reasonText(reason)).font(.caption)
            }
            Spacer(minLength: 0)
            if reason == .noAnswer || reason == .busy {
                Button("Try again") { chat.retry() }
                    .font(.caption.weight(.semibold))
                    .buttonStyle(.bordered)
            }
        }
        .accessibilityElement(children: .combine)
    }

    private func reasonText(_ reason: HostedChatStore.NotCurrentReason) -> String {
        switch reason {
        case .noConnection:    return HostedChatCopy.noConnection
        case .hostUnreachable: return HostedChatCopy.hostUnreachable(host)
        case .noAnswer:        return HostedChatCopy.noAnswer(host)
        case .busy:            return HostedChatCopy.busy(host)
        }
    }

    // MARK: - Body states

    private var staysCard: some View {
        Text(HostedChatCopy.staysOnHost(host))
            .font(.headline)
            .multilineTextAlignment(.center)
            .padding(24)
            .background(RoundedRectangle(cornerRadius: 12).fill(Color.secondary.opacity(0.1)))
            .padding()
            .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var isNotCurrent: Bool {
        if case .notCurrent = chat.phase { return true }
        return false
    }

    private var conversation: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 12) {
                    Text(HostedChatCopy.earlierOnHost(host))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, alignment: .center)
                    ForEach(chat.turns, id: \.id) { turn in
                        TurnCard(turn: turn, canAnswer: false, onAnswer: { _ in }, expandableTools: host)
                    }
                    Color.clear.frame(height: 1)
                        .id(Self.bottomID)
                        .onAppear { atBottom = true }
                        .onDisappear { atBottom = false }
                }
                .padding()
                .frame(maxWidth: 720)
                .frame(maxWidth: .infinity)
            }
            .defaultScrollAnchor(.bottom)
            .opacity(isNotCurrent ? 0.55 : 1)
            .onChange(of: chat.lastUpdated) { _, _ in
                if atBottom { proxy.scrollTo(Self.bottomID, anchor: .bottom) }
            }
        }
    }
}
