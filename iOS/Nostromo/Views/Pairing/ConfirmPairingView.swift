// Nostromo iOS — ConfirmPairingView.swift
//
// Shown only after a successful `PairCheck` (D4). The name is editable; the D6 line says what
// pairing will do to this device's current pairing. Nothing here mentions mail, calendar or todos. The
// server key is the one the pairing socket is pinned to (T3).

import SwiftUI
import NostromoKit

struct ConfirmPairingView: View {
    private static func word(for entry: KeyEntry) -> String {
        switch entry {
        case .typed: return "typed"
        case .link: return "opened"
        default: return "scanned"
        }
    }

    @ObservedObject var model: PairingFlowModel
    let confirmation: PairingConfirmation
    let kindName: String
    let isPairing: Bool

    var body: some View {
        Form {
            switch confirmation.existing {
            case .none:
                EmptyView()
            case .sameServer:
                Section { Text(PairingCopy.replacesPairing(kind: kindName)) }
            case .differentServer(let oldAddress, let oldPort):
                Section {
                    Label(PairingCopy.differentServer(kind: kindName,
                                                      old: PairingCopy.endpoint(address: oldAddress, port: oldPort),
                                                      new: PairingCopy.endpoint(address: confirmation.address,
                                                                                port: confirmation.port)),
                          systemImage: "exclamationmark.triangle.fill")
                        .foregroundStyle(.red)
                }
            case .differentServerNoAddress:
                Section {
                    Label(PairingCopy.differentServerNoAddress(kind: kindName,
                                                               new: PairingCopy.endpoint(address: confirmation.address,
                                                                                         port: confirmation.port)),
                          systemImage: "exclamationmark.triangle.fill")
                        .foregroundStyle(.red)
                }
            }
            if let previousKey = confirmation.previousKey {
                Section {
                    Label(PairingCopy.differentServerKey(kind: kindName, old: previousKey,
                                                         new: confirmation.pin.fingerprint,
                                                         entry: Self.word(for: confirmation.entry)),
                          systemImage: "key.slash")
                        .foregroundStyle(.red)
                }
            }
            Section {
                Text(PairingCopy.confirmation(kind: kindName, address: confirmation.address))
                    .font(.headline)
                LabeledContent("Address", value: confirmation.address)
                LabeledContent("Port", value: String(confirmation.port))
                LabeledContent("Code", value: confirmation.code)
                LabeledContent("Server key") {
                    Text(confirmation.pin.fingerprint).font(.system(.body, design: .monospaced))
                }
                TextField("Name", text: $model.name)
                    .textInputAutocapitalization(.words)
                    .autocorrectionDisabled()
            } header: {
                Text("Name")
            }
            Section {
                Button {
                    Task { await model.confirm() }
                } label: {
                    HStack {
                        Text("Pair").frame(maxWidth: .infinity)
                        if isPairing { ProgressView() }
                    }
                }
                // Another server key: Pair is chosen by hand, never by Return.
                .keyboardShortcut(confirmation.previousKey == nil ? .defaultAction : nil)
                .disabled(isPairing)
            }
        }
        .navigationTitle(PairingCopy.title)
        .navigationBarTitleDisplayMode(.inline)
    }
}
