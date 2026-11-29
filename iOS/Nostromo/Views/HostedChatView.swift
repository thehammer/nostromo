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

    var body: some View {
        // The Kit store outlives this view (DaemonStore keeps it), so a width-class rebuild
        // gets the same instance back and neither reloads nor jumps.
        HostedChatContent(chat: store.hostedChatStore(host: host, tag: tag),
                          host: host, tag: tag, label: label,
                          hasPendingDecision: (store.hostedDecisions[host] ?? []).contains { $0.tag == tag })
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
        .onAppear { chat.open() }
        .onDisappear { chat.close() }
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
                if chat.phase != .staysOnHost,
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
            .opacity(isNotCurrent ? 0.55 : 1)
            .onChange(of: chat.lastUpdated) { _, _ in
                if atBottom { proxy.scrollTo(Self.bottomID, anchor: .bottom) }
            }
        }
    }
}
