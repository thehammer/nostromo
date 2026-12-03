// Nostromo iOS — SendingUnlockedBar.swift
//
// "Sending unlocked" with a Lock control, visible exactly while an Act session is open (PRD A20,
// D3). It reads `ActSession.isUnlocked` and draws nothing otherwise; Lock ends the session.
// Control Center, a banner, the Face ID sheet and Split View do not end it: that is Kit's rule.

import SwiftUI
import NostromoKit

struct SendingUnlockedBar: View {
    @ObservedObject var session: ActSession

    var body: some View {
        if session.isUnlocked {
            HStack(spacing: 8) {
                Image(systemName: "lock.open.fill").imageScale(.small)
                Text(HostedChatCopy.sendingUnlocked)
                    .font(.caption.weight(.semibold))
                Spacer(minLength: 0)
                Button(HostedChatCopy.lock) { session.lock() }
                    .font(.caption.weight(.semibold))
                    .buttonStyle(.bordered)
                    .controlSize(.small)
            }
            .padding(.horizontal)
            .padding(.vertical, 6)
            .frame(maxWidth: .infinity)
            .background(Color.orange.opacity(0.18))
            .accessibilityElement(children: .contain)
        }
    }
}
