// Nostromo watchOS — PairingView.swift
//
// Not paired. Two ways in, both through the iPhone:
//   * Pair with your iPhone: the phone's Settings ▸ Devices ▸ Add Apple Watch sends the code; the watch
//     redeems it as soon as it arrives.
//   * Use a pairing code: a Mac's code. The phone reads the primary's key first and the watch shows it to
//     compare with the Mac's BEFORE the code is sent.

import SwiftUI
import NostromoKit

struct PairingView: View {
    @EnvironmentObject var model: WatchAppModel
    @ObservedObject var pairing: WatchPairingModel
    @State private var code = ""

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 10) {
                switch pairing.state {
                case .checkingKey, .redeeming:
                    ProgressView()
                        .frame(maxWidth: .infinity)
                case .compareKey(let fingerprint):
                    compareKey(fingerprint)
                default:
                    start
                }
                if let message = pairing.message {
                    Text(message)
                        .font(.footnote)
                        .foregroundStyle(.orange)
                }
            }
        }
        .navigationTitle("Nostromo")
    }

    private var start: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(WatchPairingCopy.pairWithPhone)
                .font(.headline)
            Text(WatchPairingCopy.pairWithPhoneHint)
                .font(.footnote)
                .foregroundStyle(.secondary)
            if !model.phoneReachable {
                Text(WatchPairingCopy.phoneNotReachableToPair)
                    .font(.footnote)
                    .foregroundStyle(.orange)
            }
            Button(WatchPairingCopy.useCode) {
                code = ""
                Task { await pairing.checkServerKey() }
            }
        }
    }

    private func compareKey(_ fingerprint: String) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(WatchPairingCopy.compareKey)
                .font(.footnote)
            Text(fingerprint)
                .font(.system(.body, design: .monospaced))
                .accessibilityLabel(Text(fingerprint).speechSpellsOutCharacters())
            TextField("Code", text: $code)
            Button("Pair") {
                Task { await pairing.confirmKeyAndPair(code: code) }
            }
            .disabled(code.trimmingCharacters(in: .whitespaces).isEmpty)
            Button("Cancel", role: .cancel) { pairing.cancel() }
        }
    }
}
