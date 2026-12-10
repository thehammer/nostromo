// Nostromo iOS — PairWithNostromoView.swift
//
// The first screen with no pairing: the title, the instruction, Scan Code and Enter Code Instead,
// and nothing else (PRD-AC1) but the "Forgotten on this iPhone" notice after an un-pair that could
// not reach the server (PRD AC31). It asks for no permission: the camera is requested only when the
// scanner appears, and iOS's Local Network question only after a scan or a typed submit.
// With a hardware keyboard, Return activates Enter Code Instead and a typed digit opens the typed
// path (the address first: the code is asked for only after the server key is checked, T3).

import SwiftUI
import NostromoKit

struct PairWithNostromoView: View {
    let onScan: () -> Void
    let onEnterCode: () -> Void
    /// A digit typed on a hardware keyboard: jump into the code field with it.
    let onDigit: (String) -> Void
    /// Advanced: switch to the old local-network transport (Bonjour, no pairing) and show the tabs.
    let onUseLegacy: () -> Void
    /// Shown under the instructions: what an un-pair that could not reach the server left behind.
    var notice: String? = nil

    var body: some View {
        VStack(spacing: 24) {
            Spacer()
            Text(PairingCopy.title)
                .font(.largeTitle.weight(.bold))
            Text(PairingCopy.instructions)
                .font(.body)
                .multilineTextAlignment(.center)
                .foregroundStyle(.secondary)
            if let notice {
                Text(notice)
                    .font(.footnote)
                    .multilineTextAlignment(.center)
                    .foregroundStyle(.secondary)
                    .padding(12)
                    .frame(maxWidth: .infinity)
                    .background(Color(.secondarySystemBackground), in: RoundedRectangle(cornerRadius: 10))
            }
            Spacer()
            VStack(spacing: 12) {
                Button(action: onScan) {
                    Text("Scan Code").frame(maxWidth: .infinity)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.large)

                Button(action: onEnterCode) {
                    Text("Enter Code Instead").frame(maxWidth: .infinity)
                }
                .buttonStyle(.bordered)
                .controlSize(.large)
                .keyboardShortcut(.defaultAction)

                Button(action: onUseLegacy) {
                    Text("Advanced: Use local network (legacy)")
                        .font(.footnote)
                }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)
                .padding(.top, 4)
            }
        }
        .padding(24)
        .focusable()
        .onKeyPress(characters: .decimalDigits) { press in
            onDigit(press.characters)
            return .handled
        }
    }
}
