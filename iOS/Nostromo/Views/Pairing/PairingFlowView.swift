// Nostromo iOS — PairingFlowView.swift
//
// The container for first launch, re-pairing and securing: the start screen, the scanner or typed
// entry, the server-key check, the code check, the confirmation, "Secure this iPhone's connection",
// and the failure states. The rules live in `PairingFlowModel` (Kit); this view only renders its steps.
//
// Pairing is TLS only (T3): a scanned code needs `fp`; a typed one reads the server key and shows it
// before the code field appears. Settings ▸ Connection opens this view in a securing entry.

import SwiftUI
import NostromoKit

struct PairingFlowView: View {
    @EnvironmentObject private var session: AppSession
    @StateObject private var model: PairingFlowModel

    /// How the flow starts when it secures an existing pairing (Settings ▸ Connection).
    enum SecureEntry {
        /// Scan the code on a secured Mac.
        case scan
        /// Compare the server key, then type the code.
        case compareKey
    }

    private let initialLink: PairLink?
    private let secureEntry: SecureEntry?
    private let onCancel: (() -> Void)?

    private enum Screen { case start, scanner, entry }
    @State private var screen: Screen
    @State private var address: String
    @State private var code: String = ""

    /// `link` applies a scanned QR or a system-Camera link straight away. `canCancel` is true when this
    /// is shown over a paired app.
    init(session: AppSession, link: PairLink? = nil, prefillAddress: String? = nil,
         secureEntry: SecureEntry? = nil, onCancel: (() -> Void)? = nil) {
        _model = StateObject(wrappedValue: session.makePairingModel())
        initialLink = link
        self.secureEntry = secureEntry
        self.onCancel = onCancel
        _screen = State(initialValue: secureEntry == .scan ? .scanner : .start)
        _address = State(initialValue: link?.host ?? prefillAddress ?? ConnectionSettings.lastAddress ?? "")
    }

    var body: some View {
        NavigationStack {
            content
                .toolbar {
                    if let onCancel {
                        ToolbarItem(placement: .cancellationAction) { Button("Cancel", action: onCancel) }
                    }
                }
        }
        .task {
            if let link = initialLink {
                // A link (Camera, Safari) never replaces a saved server key: only Settings does.
                await model.begin(link: link, entry: .link)
            } else if secureEntry == .compareKey {
                await model.checkKey(address: session.serverAddress, port: session.serverPort, purpose: .secure)
            }
        }
    }

    @ViewBuilder
    private var content: some View {
        switch model.step {
        case .idle:
            switch screen {
            case .start:
                PairWithNostromoView(onScan: { screen = .scanner },
                                     onEnterCode: { screen = .entry },
                                     onDigit: { _ in screen = .entry },
                                     onUseLegacy: { session.setTransport(.legacyTCP) },
                                     notice: session.forgottenNotice)
            case .scanner:
                QRScannerView(onLink: { link in
                    address = link.host
                    Task { await model.begin(link: link, entry: secureEntry != nil ? .settingsReplace : .scan) }
                }, onEnterCode: secureEntry == nil ? { screen = .entry } : nil,
                   caption: secureEntry == nil ? nil : SecurityCopy.scanCaption(kind: model.kindName))
            case .entry:
                EnterAddressView(address: $address) { host, port in
                    Task { await model.checkKey(address: host, port: port, purpose: .pair) }
                }
            }
        case .probing:
            ProgressView("Reading the server key…").frame(maxWidth: .infinity, maxHeight: .infinity)
        case .checkingKey(let check):
            KeyCheckView(check: check, kindName: model.kindName,
                         onMatches: model.keyMatches, onDoesNotMatch: model.keyDoesNotMatch)
        case .enteringCode(let check):
            EnterCodeView(code: $code, title: check.purpose == .secure ? SecurityCopy.enterSecureCode : "Code") { digits in
                Task { await model.submitCode(digits) }
            }
        case .keyRejected:
            VStack(spacing: 16) {
                Label(SecurityCopy.keyRejected(kind: model.kindName), systemImage: "exclamationmark.shield.fill")
                    .foregroundStyle(.red)
                    .font(.headline)
                    .multilineTextAlignment(.center)
                if let onCancel { Button("Done", action: onCancel).buttonStyle(.borderedProminent) }
            }
            .padding(24)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        case .offeringSecure(let offer):
            SecureOfferView(offer: offer, kindName: model.kindName,
                            onSecure: { Task { await model.confirmSecure() } },
                            onPairInstead: { Task { await model.pairInsteadOfSecuring() } })
        case .securing:
            ProgressView(SecurityCopy.securing).frame(maxWidth: .infinity, maxHeight: .infinity)
        case .secured:
            VStack(spacing: 12) {
                Image(systemName: "lock.shield.fill").font(.system(size: 56)).foregroundStyle(.green)
                Text(SecurityCopy.secured(kind: model.kindName)).font(.title2.weight(.semibold))
                    .multilineTextAlignment(.center)
                if let onCancel { Button("Done", action: onCancel).buttonStyle(.borderedProminent).keyboardShortcut(.defaultAction) }
            }
            .padding(24)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .accessibilityElement(children: .combine)
        case .checking:
            ProgressView("Checking the code…").frame(maxWidth: .infinity, maxHeight: .infinity)
        case .confirming(let confirmation), .pairing(let confirmation):
            ConfirmPairingView(model: model, confirmation: confirmation,
                               kindName: model.kindName, isPairing: isPairing)
        case .succeeded(let name):
            PairingSuccessView(name: name)
        case .failed(let failure, let failedAddress, let confirmation):
            VStack(spacing: 16) {
                PairingErrorBanner(failure: failure, address: failedAddress, kindName: model.kindName,
                                   securing: isSecuringFailure(failure))
                if let confirmation {
                    ConfirmPairingView(model: model, confirmation: confirmation,
                                       kindName: model.kindName, isPairing: false)
                } else if secureEntry != nil || isSecuringFailure(failure) {
                    if let onCancel { Button("Done", action: onCancel).buttonStyle(.borderedProminent) }
                    Spacer()
                } else {
                    EnterAddressView(address: $address, showsTryAgain: true) { host, port in
                        Task { await model.checkKey(address: host, port: port, purpose: .pair) }
                    }
                }
            }
        }
    }

    private var isPairing: Bool {
        if case .pairing = model.step { return true }
        return false
    }

    private func isSecuringFailure(_ failure: PairingFailure) -> Bool {
        switch failure {
        case .securingRefused, .signingCancelled: return true
        default: return secureEntry != nil
        }
    }
}

/// "Secure this iPhone's connection" for a scanned code: the device keeps its name, Act grant and
/// acceptances; the code is used once to replace the token on the pinned connection.
struct SecureOfferView: View {
    let offer: SecureOffer
    let kindName: String
    let onSecure: () -> Void
    let onPairInstead: () -> Void

    var body: some View {
        Form {
            Section {
                Text(SecurityCopy.keepsPairing(kind: kindName))
                LabeledContent("Server key") {
                    Text(offer.pin.fingerprint).font(.system(.body, design: .monospaced))
                }
                LabeledContent("Address", value: offer.address)
            }
            if let oldKey = offer.replacesKey {
                Section {
                    Label(SecurityCopy.replacesKey(kind: kindName, old: oldKey), systemImage: "exclamationmark.shield.fill")
                        .foregroundStyle(.red)
                }
            }
            if let old = offer.previousAddress {
                Section {
                    Label(SecurityCopy.addressChanged(kind: kindName, old: old, new: offer.address),
                          systemImage: "exclamationmark.triangle.fill")
                        .foregroundStyle(.orange)
                    Button(SecurityCopy.pairInstead(address: offer.address), action: onPairInstead)
                }
            }
            Section {
                // With an address change the operator must choose deliberately: no default action.
                if offer.previousAddress == nil, offer.replacesKey == nil {
                    Button(SecurityCopy.secureOfferTitle(kind: kindName), action: onSecure)
                        .keyboardShortcut(.defaultAction)
                } else {
                    Button(SecurityCopy.secureOfferTitle(kind: kindName), action: onSecure)
                }
            }
        }
        .navigationTitle(SecurityCopy.secureAction(kind: kindName))
        .navigationBarTitleDisplayMode(.inline)
    }
}
