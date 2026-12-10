// Nostromo iOS — EnterCodeView.swift
//
// The typed path, in two screens (T3, decision T-D4): first the server address (pre-filled with the
// last one used, PRD-AC5), which reads the server's key and nothing else; then, only after the person
// said the key matches (`KeyCheckView`), the six digits. Digits only; the code submits on the sixth
// digit or on Return. `@FocusState` puts the cursor in the field so the whole path works from a
// hardware keyboard with no touches (PRD-AC4).

import SwiftUI
import NostromoKit

/// The server address. Continue reads its key (`PairingFlowModel.checkKey`).
struct EnterAddressView: View {
    @Binding var address: String
    /// After a failure the address stays put and one tap tries again.
    var showsTryAgain = false
    /// Host and port, once the address is usable.
    let onSubmit: (String, UInt16) -> Void

    @FocusState private var focused: Bool

    var body: some View {
        Form {
            Section {
                TextField("10.0.0.5", text: $address)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .keyboardType(.URL)
                    .focused($focused)
                    .submitLabel(.continue)
                    .onSubmit(submit)
            } header: {
                Text("Server address")
            } footer: {
                Text(PairingCopy.addressHint)
            }
            Section {
                Button(showsTryAgain ? "Try Again" : "Continue", action: submit)
                    .keyboardShortcut(.defaultAction)
                    .disabled(EnterCodeView.parse(address: address) == nil)
            }
        }
        .navigationTitle("Enter Code")
        .navigationBarTitleDisplayMode(.inline)
        .onAppear { focused = true }
    }

    private func submit() {
        guard let target = EnterCodeView.parse(address: address) else { return }
        onSubmit(target.host, target.port)
    }
}

/// The six digits, shown only after the server key was checked.
struct EnterCodeView: View {
    @Binding var code: String
    /// What the field is for: pairing, or securing this device's existing pairing.
    var title: String = "Code"
    let onSubmit: (String) -> Void

    @FocusState private var focused: Bool

    var body: some View {
        Form {
            Section {
                TextField("123456", text: $code)
                    .keyboardType(.numberPad)
                    .focused($focused)
                    .submitLabel(.go)
                    .onSubmit(submit)
                    .onChange(of: code) { _, new in
                        let digits = String(new.filter { $0.isASCII && $0.isNumber }.prefix(6))
                        if digits != new { code = digits }
                        if digits.count == 6 { submit() }
                    }
            } header: {
                Text(title)
            } footer: {
                Text(SecurityCopy.codeTriesHint)
            }
            Section {
                Button("Continue", action: submit)
                    .keyboardShortcut(.defaultAction)
                    .disabled(!PairLink.isValidCode(code))
            }
        }
        .navigationTitle("Enter Code")
        .navigationBarTitleDisplayMode(.inline)
        .onAppear { focused = true }
    }

    private func submit() {
        guard PairLink.isValidCode(code) else { return }
        onSubmit(code)
    }

    /// `10.0.0.5`, `10.0.0.5:47101`, `kobe.local`, `[fd00::1]:47101`.
    static func parse(address: String) -> (host: String, port: UInt16)? {
        let text = address.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return nil }
        let defaultPort = ConnectionSettings.webSocketPort
        if text.hasPrefix("["), let close = text.firstIndex(of: "]") {
            let host = String(text[text.startIndex...close])
            let rest = text[text.index(after: close)...]
            guard PairLink.isValidHost(host) else { return nil }
            if rest.hasPrefix(":"), let port = UInt16(rest.dropFirst()), port > 0 { return (host, port) }
            return rest.isEmpty ? (host, defaultPort) : nil
        }
        let parts = text.split(separator: ":", omittingEmptySubsequences: false)
        if parts.count == 2, let port = UInt16(parts[1]), port > 0, PairLink.isValidHost(String(parts[0])) {
            return (String(parts[0]), port)
        }
        return parts.count == 1 && PairLink.isValidHost(text) ? (text, defaultPort) : nil
    }
}

/// "Check the server key": the fingerprint, It matches / It doesn't match. Return is It matches;
/// Escape is It doesn't match. VoiceOver reads the fingerprint group by group, character by character.
struct KeyCheckView: View {
    let check: KeyCheck
    let kindName: String
    let onMatches: () -> Void
    let onDoesNotMatch: () -> Void

    var body: some View {
        Form {
            Section {
                Text(check.purpose == .pair ? SecurityCopy.keyCheckPrompt : SecurityCopy.compareKeyPrompt)
                Text(check.fingerprint)
                    .font(.system(.title2, design: .monospaced).weight(.semibold))
                    .textSelection(.enabled)
                    // Group by group ("4F2A, 91C3, ..."), each character spelled out.
                    .accessibilityLabel(Text(check.fingerprint.split(separator: " ").joined(separator: ", "))
                        .speechSpellsOutCharacters())
                LabeledContent("Address", value: check.address)
            }
            if let oldKey = check.replacesKey {
                Section {
                    Label(SecurityCopy.replacesKey(kind: kindName, old: oldKey), systemImage: "exclamationmark.shield.fill")
                        .foregroundStyle(.red)
                }
            }
            Section {
                // A key that replaces the saved one is never the keyboard default.
                if check.replacesKey == nil {
                    Button(SecurityCopy.itMatches, action: onMatches)
                        .keyboardShortcut(.defaultAction)
                } else {
                    Button(SecurityCopy.itMatches, action: onMatches)
                }
                Button(SecurityCopy.itDoesNotMatch, role: .destructive, action: onDoesNotMatch)
                    .keyboardShortcut(.cancelAction)
            }
        }
        .navigationTitle(SecurityCopy.checkKeyTitle)
        .navigationBarTitleDisplayMode(.inline)
    }
}
