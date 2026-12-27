// Nostromo iOS — DeviceSettingsView.swift
//
// Device Settings: the server address (editable without re-pairing), Connection (secure with the
// server key's fingerprint, or Not secure with Secure this iPhone), this device's name, the one
// Q2 sentence where a sharing scope would be (no control: nothing can be turned on), Sending (the Act
// tier, this device's key fingerprint, the hosts that accepted it), Devices (Add Apple Watch), Un-pair, and
// Advanced -> Local network (legacy), which is the only way to the old TCP transport.

import SwiftUI
import NostromoKit

struct DeviceSettingsView: View {
    @EnvironmentObject var session: AppSession
    @Environment(\.dismiss) private var dismiss

    @State private var address: String = ""
    @State private var confirmUnpair = false
    @State private var working = false
    @State private var securing: PairingFlowView.SecureEntry?
    @AppStorage(ScreenshotOfferSetting.key) private var offerScreenshots = true

    var body: some View {
        NavigationStack {
            Form {
                Section("Server address") {
                    TextField("10.0.0.5", text: $address)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .keyboardType(.URL)
                        .onSubmit(saveAddress)
                    Button("Save Address", action: saveAddress)
                        .disabled(EnterCodeView.parse(address: address) == nil || address == session.serverAddress)
                }
                ConnectionSection(securing: $securing)
                Section("This \(session.kindName)") {
                    LabeledContent("Name", value: session.credential?.name ?? "")
                    Text(BuildIdentity.reported.displayLine).foregroundStyle(.secondary).textSelection(.enabled)
                    Text(PairingCopy.notShared).foregroundStyle(.secondary)
                    NavigationLink("Performance") { PerformanceSettingsView() }
                }
                if let store = session.store, let link = session.watchLink {
                    AddWatchSection(store: store, link: link)
                }
                if let actStore = session.store?.deviceActStore {
                    SendingSettingsSection(actStore: actStore)
                    Section {
                        Toggle(ScreenshotOfferCopy.settingTitle, isOn: $offerScreenshots)
                    } footer: {
                        Text(ScreenshotOfferCopy.settingFooter)
                    }
                }
                if let push = session.push {
                    Section {
                        NavigationLink("Notifications") {
                            NotificationSettingsView().environmentObject(push)
                        }
                    }
                }
                Section {
                    Button("Un-pair This \(session.kindName)", role: .destructive) { confirmUnpair = true }
                        .disabled(working)
                }
                Section("Advanced") {
                    NavigationLink("Local network (legacy)") { LegacyTransportSettingsView() }
                }
            }
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .reportsScreen(.settings)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } }
            }
            .onAppear { address = session.serverAddress }
            .fullScreenCover(item: $securing) { entry in
                PairingFlowView(session: session, secureEntry: entry) { securing = nil }
                    .environmentObject(session)
            }
            .confirmationDialog("Un-pair this \(session.kindName)?", isPresented: $confirmUnpair, titleVisibility: .visible) {
                Button("Un-pair", role: .destructive) {
                    working = true
                    Task {
                        await session.unpair()
                        working = false
                        dismiss()
                    }
                }
            } message: {
                Text("It will forget Nostromo's content and need to pair again.")
            }
            .appCover(securing != nil)
            .appCover(confirmUnpair)
        }
    }

    private func saveAddress() {
        guard let target = EnterCodeView.parse(address: address) else { return }
        session.changeAddress(to: target.host, port: target.port)
    }
}

/// Settings ▸ Connection: `Secure · 4F2A 91C3 7B10 E5D2` once the pairing is pinned AND its token
/// was minted over TLS; otherwise `Not secure` with Secure this iPhone (scan a secured Mac's code, or
/// compare the server key and type the code). `tls_v1` in the Welcome only adds a caption: it never
/// pins anything.
private struct ConnectionSection: View {
    @EnvironmentObject var session: AppSession
    @Binding var securing: PairingFlowView.SecureEntry?

    var body: some View {
        // Read again whenever the client wrote the credential.
        let _ = session.credentialRevision
        let credential = session.credential
        Section {
            if let credential, credential.isSecure, let pin = credential.serverPin {
                Label(SecurityCopy.secureRow(fingerprint: pin.fingerprint), systemImage: "lock.fill")
                    .accessibilityLabel(Text("Secure. Server key \(pin.fingerprint.split(separator: " ").joined(separator: ", "))")
                        .speechSpellsOutCharacters())
            } else {
                Label(SecurityCopy.notSecureRow, systemImage: "lock.open")
            }
            // Not secure yet, or the server now shows another key: secure (again) from here.
            if credential?.isSecure != true || session.serverKeyChanged {
                DisclosureGroup(SecurityCopy.secureAction(kind: session.kindName)) {
                    VStack(alignment: .leading, spacing: 4) {
                        Button(SecurityCopy.scanOption) { securing = .scan }
                        Text(SecurityCopy.scanCaption(kind: session.kindName))
                            .font(.footnote).foregroundStyle(.secondary)
                    }
                    Button(SecurityCopy.compareOption) { securing = .compareKey }
                }
            }
        } header: {
            Text(SecurityCopy.connectionSection)
        } footer: {
            if session.serverOffersTLS, credential?.isSecure != true {
                Text(SecurityCopy.serverOffersTLS)
            }
        }
    }
}

/// Settings ▸ Devices ▸ Add Apple Watch: shown when a watch is paired with this phone and has the app.
/// Needs Act and a fresh Face ID; the watch then finishes pairing through this phone.
private struct AddWatchSection: View {
    @ObservedObject var link: WatchLink
    @StateObject private var model: CompanionPairingModel

    init(store: DaemonStore, link: WatchLink) {
        self.link = link
        _model = StateObject(wrappedValue: store.makeCompanionPairing(link: link))
    }

    var body: some View {
        if model.isOffered {
            Section {
                Button(CompanionPairingCopy.addRow) { Task { await model.addWatch() } }
                    .disabled(model.isBusy)
                if let line = resultLine {
                    Text(line).foregroundStyle(.secondary)
                }
            } header: {
                Text("Devices")
            } footer: {
                if !model.holdsAct { Text(CompanionPairingCopy.needsAct) }
            }
        }
    }

    private var resultLine: String? {
        switch model.state {
        case .idle, .authenticating: return nil
        case .requesting: return CompanionPairingCopy.requesting
        case .sentToWatch: return CompanionPairingCopy.finishOnWatch
        case .paired(let name): return CompanionPairingCopy.paired(name: name)
        case .expired: return CompanionPairingCopy.expired
        case .failed(let line): return line == CompanionPairingCopy.needsAct && !model.holdsAct ? nil : line
        }
    }
}

extension PairingFlowView.SecureEntry: Identifiable {
    var id: Self { self }
}

/// Advanced -> Local network (legacy): the old unauthenticated TCP transport and Bonjour discovery.
private struct LegacyTransportSettingsView: View {
    @EnvironmentObject var session: AppSession
    @State private var legacy = ConnectionSettings.transport == .legacyTCP

    var body: some View {
        Form {
            Section {
                Toggle("Use legacy local-network transport", isOn: $legacy)
                    .onChange(of: legacy) { _, on in session.setTransport(on ? .legacyTCP : .webSocket) }
            } footer: {
                Text("Connects to a Nostromo daemon on your local network by Bonjour, without pairing.")
            }
            if legacy, let store = session.store {
                Section {
                    NavigationLink("Connection Settings") { ConnectionSettingsView(store: store) }
                    NavigationLink("Find on Network") { DaemonDiscoveryView(store: store) }
                }
            }
        }
        .navigationTitle("Local network (legacy)")
        .navigationBarTitleDisplayMode(.inline)
    }
}
