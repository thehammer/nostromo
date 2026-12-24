// The code, the instruction and the server key, at 10-foot sizes, and what each ending says.

import NostromoKit
import SwiftUI

struct PairingCodeView: View {
    @ObservedObject var flow: TvPairingFlow
    let serverName: String
    let onPaired: () -> Void

    var body: some View {
        VStack(spacing: 36) {
            switch flow.state {
            case .browsing, .requesting:
                ProgressView()
                Text("Asking \(serverName) for a code…").font(.system(size: 44)).foregroundStyle(.secondary)
            case .showingCode(let code, let fingerprint, _):
                Text(TvPairingCopy.splitCode(code))
                    .font(.system(size: 160, weight: .bold, design: .monospaced)).lineLimit(1)
                    .accessibilityLabel(code.map(String.init).joined(separator: " "))
                Text(TvPairingCopy.approveInstruction(code: code, server: serverName))
                    .font(.system(size: 40)).multilineTextAlignment(.center).lineLimit(4)
                Text(TvPairingCopy.serverKey(fingerprint))
                    .font(.system(size: 44, weight: .semibold, design: .monospaced))
                    .lineLimit(1).layoutPriority(1)
            case .approved:
                Text(TvPairingCopy.paired).font(.system(size: 76, weight: .bold))
                    .task { onPaired() }
            case .denied:
                message(TvPairingCopy.declined, action: TvPairingCopy.tryAgain) { await flow.restart() }
            case .expired:
                message(TvPairingCopy.expired, action: TvPairingCopy.newCode) { await flow.restart() }
            case .keyChanged:
                message(TvPairingCopy.keyChanged, action: TvPairingCopy.startAgain) { flow.reset() }
            case .rateLimited(let seconds):
                message(TvPairingCopy.rateLimited(seconds: seconds), action: TvPairingCopy.tryAgain) { await flow.restart() }
            case .failed(let failure):
                message(Self.text(failure), action: TvPairingCopy.tryAgain) { await flow.restart() }
            }
        }
        .padding(60)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color.black.ignoresSafeArea())
    }

    private func message(_ text: String, action: String, perform: @escaping () async -> Void) -> some View {
        VStack(spacing: 40) {
            Text(text).font(.system(size: 56, weight: .semibold)).multilineTextAlignment(.center)
            Button(action) { Task { await perform() } }.font(.system(size: 44))
        }
    }

    private static func text(_ failure: TvPairingFailure) -> String {
        switch failure {
        case .unreachable: return TvPairingCopy.unreachable
        case .notNostromo: return TvPairingCopy.notNostromo
        case .notSaved: return "Couldn't save the pairing."
        }
    }
}
