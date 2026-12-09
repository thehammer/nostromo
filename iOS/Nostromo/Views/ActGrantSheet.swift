// Nostromo iOS — ActGrantSheet.swift
//
// Grant step 2 on the phone: "Allow this <device> to send to sessions?" with the countdown and
// Allow (Face ID) / Not now. Confirming goes through the Kit (`DeviceActStore.confirm`); the sheet
// signs and sends nothing itself, and reads the fingerprint the Kit publishes (no view loads a
// key). Before Allow no fingerprint is shown (an existing key is about to be replaced); after
// Allow the sheet stays up with the NEW key's fingerprint and "Waiting for your Mac", until Done.
// What it shows and which buttons it has come from `ActGrantSheetModel` (Kit). Also the plain
// alerts: a contested or lapsed request, and the key-mismatch alarm ("Another device confirmed this
// grant") with its Withdraw, which asks first.

import SwiftUI
import NostromoKit

/// Withdraw: deletes this device's key and ends sending, so it asks first.
struct WithdrawButton: View {
    @ObservedObject var actStore: DeviceActStore
    @State private var confirming = false

    var body: some View {
        Button(ActGrantCopy.withdraw, role: .destructive) { confirming = true }
            .confirmationDialog(ActGrantCopy.withdrawTitle(device: actStore.deviceName), isPresented: $confirming,
                                titleVisibility: .visible) {
                Button(ActGrantCopy.withdraw, role: .destructive) { actStore.withdraw() }
                Button(ActCopy.keep, role: .cancel) {}
            } message: {
                Text(ActGrantCopy.withdrawMessage)
            }
            // Drawn in `ActAlarmBanner`, beside a chat: the confirmation covers it.
            .appCover(confirming)
    }
}

struct ActGrantSheet: View {
    @ObservedObject var actStore: DeviceActStore
    let offer: DeviceActStore.PendingOffer
    let kindName: String
    let onClose: () -> Void

    @State private var outcome: DeviceActStore.ConfirmOutcome?
    @State private var working = false

    private var model: ActGrantSheetModel {
        ActGrantSheetModel(outcome: outcome, working: working,
                           hadExistingKey: actStore.keyFingerprint != nil,
                           newFingerprint: actStore.keyFingerprint)
    }

    var body: some View {
        let model = self.model
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    Text(ActGrantCopy.title(device: kindName)).font(.title3.weight(.semibold))
                    if let alert = actStore.alert { alertView(alert) }
                    if let notice = actStore.keyBrokenNotice { brokenKeyView(notice) }
                    countdown
                    keyView(model)
                    if let text = model.statusText {
                        Text(text).font(.callout).foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding()
            }
            .safeAreaInset(edge: .bottom) { buttons(model) }
            .navigationBarTitleDisplayMode(.inline)
        }
        .presentationDetents([.medium, .large])
    }

    private var countdown: some View {
        TimelineView(.periodic(from: .now, by: 1)) { context in
            if let expiresAt = offer.expiresAt {
                let remaining = expiresAt.timeIntervalSince(context.date)
                Text(remaining > 0 ? ActGrantCopy.countdown(remaining) : ActGrantCopy.lapsedNow)
                    .font(.callout.monospacedDigit())
                    .foregroundStyle(remaining > 0 ? Color.secondary : Color.red)
            }
        }
    }

    private func keyView(_ model: ActGrantSheetModel) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            if let fingerprint = model.fingerprintShown {
                Text("Key fingerprint").font(.caption).foregroundStyle(.secondary)
                // Never truncated, at any Dynamic Type size: it wraps at its spaces instead.
                Text(fingerprint)
                    .font(.system(.title3, design: .monospaced))
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            } else if let note = model.keyNote {
                Text(note).font(.caption).foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    private func buttons(_ model: ActGrantSheetModel) -> some View {
        HStack {
            if model.showsNotNow {
                Button(ActGrantCopy.notNow, action: onClose)
                    .buttonStyle(.bordered)
            }
            Spacer()
            if model.showsDone {
                Button(ActGrantCopy.done, action: onClose)
                    .buttonStyle(.borderedProminent)
            } else {
                Button(ActGrantCopy.allow) { allow() }
                    .buttonStyle(.borderedProminent)
                    .disabled(!model.allowEnabled)
            }
        }
        .padding()
        .background(.bar)
    }

    private func alertView(_ alert: DeviceActStore.Alert) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Label(ActGrantCopy.alert(alert), systemImage: "exclamationmark.triangle.fill")
                .font(.callout)
                .foregroundStyle(.red)
            if actStore.offersWithdraw {
                WithdrawButton(actStore: actStore)
                    .buttonStyle(.bordered)
            }
        }
    }

    private func brokenKeyView(_ notice: String) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Label(notice, systemImage: "exclamationmark.triangle.fill")
                .font(.callout)
                .foregroundStyle(.red)
            if actStore.offersWithdraw {
                WithdrawButton(actStore: actStore)
                    .buttonStyle(.bordered)
            }
        }
    }

    private func allow() {
        working = true
        Task {
            let result = await actStore.confirm(offer: offer)
            outcome = result
            working = false
        }
    }
}

/// Presents the grant sheet whenever an offer is pending, once per grant: "Not now" is remembered,
/// since the primary may send the same offer again when the device reconnects. The sheet stays up
/// after Allow until Done, although the store drops its offer once the primary answers.
struct ActGrantPresenter: ViewModifier {
    @ObservedObject var actStore: DeviceActStore
    let kindName: String
    @State private var dismissedGrants: Set<String> = []
    @State private var shown: DeviceActStore.PendingOffer?

    func body(content: Content) -> some View {
        content
            .sheet(isPresented: Binding(get: { shown != nil }, set: { if !$0 { close() } })) {
                if let shown {
                    ActGrantSheet(actStore: actStore, offer: shown, kindName: kindName, onClose: close)
                }
            }
            .appCover(shown != nil)
            .onAppear { present() }
            .onChange(of: actStore.actionableOffer) { _, _ in present() }
    }

    private func present() {
        guard shown == nil, let offer = actStore.actionableOffer, !dismissedGrants.contains(offer.grantId) else { return }
        shown = offer
    }

    private func close() {
        if let shown { dismissedGrants.insert(shown.grantId) }
        shown = nil
    }
}

/// The key-mismatch alarm, shown across the app: another device confirmed this device's grant. Also
/// the broken-key message ("can't be used. Withdraw and grant again."), with the same Withdraw.
struct ActAlarmBanner: View {
    @ObservedObject var actStore: DeviceActStore

    private var text: String? {
        actStore.alert == .keyMismatch ? ActCopy.anotherDeviceConfirmed : actStore.keyBrokenNotice
    }

    var body: some View {
        if let text {
            VStack(alignment: .leading, spacing: 6) {
                Label(text, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption.weight(.semibold))
                if actStore.offersWithdraw {
                    WithdrawButton(actStore: actStore)
                        .font(.caption.weight(.semibold))
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                }
            }
            .foregroundStyle(.red)
            .padding(.horizontal)
            .padding(.vertical, 6)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color.red.opacity(0.12))
        }
    }
}

/// Settings › Sending: the tier, this device's key fingerprint, the hosts that accepted it, and
/// any alert.
struct SendingSettingsSection: View {
    @ObservedObject var actStore: DeviceActStore

    var body: some View {
        Section("Sending") {
            LabeledContent("Tier", value: ActGrantCopy.tier(actStore.tier))
            if let fingerprint = actStore.keyFingerprint {
                LabeledContent("Key fingerprint") {
                    Text(fingerprint).font(.system(.body, design: .monospaced)).textSelection(.enabled)
                }
            }
            if actStore.tier == .act {
                if actStore.hostsAccepted.isEmpty {
                    Text("No Mac has accepted this device yet.").foregroundStyle(.secondary)
                } else {
                    LabeledContent("Accepted by", value: actStore.hostsAccepted.sorted().joined(separator: ", "))
                }
            }
            if let alert = actStore.alert {
                Label(ActGrantCopy.alert(alert), systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(.red)
            }
            if let notice = actStore.keyBrokenNotice {
                Label(notice, systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(.red)
            }
            if actStore.canWithdraw {
                WithdrawButton(actStore: actStore)
            }
        }
    }
}
