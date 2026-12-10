// Nostromo iOS — PairingErrorBanner.swift
//
// The pairing failure sentences, verbatim from `PairingCopy` and `SecurityCopy`, with the real
// address. The entered address stays in place below it, so Try Again is one tap. Local Network refused
// (D1) adds Open Settings and Try Again.

import SwiftUI
import NostromoKit

struct PairingErrorBanner: View {
    let failure: PairingFailure
    let address: String
    let kindName: String
    /// The failure ended an attempt to secure an existing pairing, not a pairing.
    var securing = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label(sentence, systemImage: "exclamationmark.triangle.fill")
                .foregroundStyle(.red)
            if failure == .unreachable, let hint = PairingCopy.addressFormHint(address: address) {
                Text(hint).font(.footnote).foregroundStyle(.secondary)
            }
            if failure == .localNetworkDenied {
                Button("Open Settings") {
                    if let url = URL(string: UIApplication.openSettingsURLString) { UIApplication.shared.open(url) }
                }
            }
        }
        .padding()
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.red.opacity(0.08))
        .accessibilityElement(children: .combine)
    }

    private var sentence: String {
        switch failure {
        case .expired: return PairingCopy.expired()
        case .invalid: return PairingCopy.invalid()
        case .notSaved where securing: return SecurityCopy.refusal(.notPermitted, kind: kindName)
        case .unreachable, .notSaved: return PairingCopy.unreachable(address: address)
        case .localNetworkDenied: return PairingCopy.localNetworkDenied(address: address)
        case .badAddress: return PairingCopy.badAddress(address: address)
        case .linkNotSecure: return SecurityCopy.linkNotSecure
        case .noTLS: return securing ? SecurityCopy.noTLSSecuring : SecurityCopy.noTLSPairing
        case .serverKeyChanged(let seen): return SecurityCopy.serverKeyChanged(seen: seen)
        case .securingRefused(let reason): return SecurityCopy.refusal(reason, kind: kindName)
        case .signingCancelled: return SecurityCopy.signingCancelled(kind: kindName)
        }
    }
}
