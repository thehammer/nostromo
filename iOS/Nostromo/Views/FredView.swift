// Nostromo iOS — FredView.swift
//
// In v1 mail, calendar and todos stay on the Mac for every device, with no way to turn sharing on
// (Q2, PRD AC34, AC56), so the Tasks tab only says so: no spinner, no empty list that looks like "no mail".
// The phone has no Fred tab.

import SwiftUI
import NostromoKit

/// The Q2 line, shown by the Tasks tab.
struct NotSharedView: View {
    var body: some View {
        VStack(spacing: 12) {
            Image(systemName: "lock")
                .font(.system(size: 40))
                .foregroundStyle(.secondary)
            Text(PairingCopy.notShared)
                .font(.title3.weight(.semibold))
                .multilineTextAlignment(.center)
        }
        .padding()
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        // One VoiceOver element: the sentence.
        .accessibilityElement(children: .combine)
    }
}
