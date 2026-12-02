// Nostromo iOS — ActGrantSheet.swift
//
// Grant step 2 on the phone: "Allow this <device> to send to sessions?" with the countdown, this
// device's key fingerprint and Allow (Face ID) / Not now. Confirming goes through the Kit
// (`DeviceActStore.confirm`); the sheet signs and sends nothing itself. Also the plain alerts: a
// contested or lapsed request, and the key-mismatch alarm ("Another device confirmed this grant")
// with its Withdraw.

import SwiftUI
import LocalAuthentication
import NostromoKit

/// The words of the grant, for the sheet and for Settings.
enum ActGrantCopy {
    static func title(device: String) -> String { "Allow this \(device) to send to sessions?" }
    static let allow = "Allow"
    static let notNow = "Not now"
    static let withdraw = "Withdraw"
    static let lapsedNow = "This request has lapsed. Ask again on your Mac."
    static let fingerprintLater = "A new key is made on this device when you allow. Its fingerprint appears here; check that it matches on your Mac."
    static let waitingForMac = "Waiting for your Mac to accept this key. Check that it shows the same fingerprint."
    static let cancelled = "Not confirmed."
    static let couldNotConfirm = "Could not confirm. Try again."

    static func countdown(_ remaining: TimeInterval) -> String {
        let seconds = max(0, Int(remaining.rounded(.up)))
        return String(format: "Expires in %d:%02d", seconds / 60, seconds % 60)
    }

    static func tier(_ tier: ActTier) -> String { tier == .act ? "Act" : "Watch" }

    /// The plain sentence for an alert.
    static func alert(_ alert: DeviceActStore.Alert) -> String {
        switch alert {
        case .contested:   return ActCopy.grantContested
        case .lapsed:      return ActCopy.grantLapsed
        case .keyMismatch: return ActCopy.anotherDeviceConfirmed
        }
    }

    static func outcome(_ outcome: DeviceActStore.ConfirmOutcome) -> String? {
        switch outcome {
        case .sent:            return waitingForMac
        case .cancelled:       return cancelled
        case .expired:         return lapsedNow
        case .noOffer, .failed: return couldNotConfirm
        }
    }
}

/// This device's own key fingerprint (what a human compares with the Mac's), nil with no key.
/// Reading the public point asks for nothing.
enum ActKeyFingerprint {
    static func current() -> String? {
        guard let signer = (try? SecureEnclaveActKeyStore().load(context: LAContext())) ?? nil else { return nil }
        return ActFingerprint.display(signer.publicKeyX963)
    }
}

struct ActGrantSheet: View {
    @ObservedObject var actStore: DeviceActStore
    let offer: DeviceActStore.PendingOffer
    let kindName: String
    let onClose: () -> Void

    @State private var fingerprint: String? = ActKeyFingerprint.current()
    @State private var outcome: DeviceActStore.ConfirmOutcome?
    @State private var working = false

    var body: some View {
        NavigationStack {
            VStack(alignment: .leading, spacing: 16) {
                Text(ActGrantCopy.title(device: kindName)).font(.title3.weight(.semibold))
                if let alert = actStore.alert { alertView(alert) }
                countdown
                fingerprintView
                if let text = outcome.flatMap(ActGrantCopy.outcome) {
                    Text(text).font(.callout).foregroundStyle(.secondary)
                }
                Spacer(minLength: 0)
                HStack {
                    Button(ActGrantCopy.notNow, action: onClose)
                        .buttonStyle(.bordered)
                    Spacer()
                    Button(ActGrantCopy.allow) { allow() }
                        .buttonStyle(.borderedProminent)
                        .disabled(working || isSent)
                }
            }
            .padding()
            .navigationBarTitleDisplayMode(.inline)
        }
        .presentationDetents([.medium, .large])
    }

    private var isSent: Bool {
        if case .sent? = outcome { return true }
        return false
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

    private var fingerprintView: some View {
        VStack(alignment: .leading, spacing: 4) {
            if let fingerprint {
                Text("Key fingerprint").font(.caption).foregroundStyle(.secondary)
                Text(fingerprint).font(.system(.title3, design: .monospaced)).textSelection(.enabled)
            } else {
                Text(ActGrantCopy.fingerprintLater).font(.caption).foregroundStyle(.secondary)
            }
        }
    }

    private func alertView(_ alert: DeviceActStore.Alert) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Label(ActGrantCopy.alert(alert), systemImage: "exclamationmark.triangle.fill")
                .font(.callout)
                .foregroundStyle(.red)
            if actStore.offersWithdraw {
                Button(ActGrantCopy.withdraw, role: .destructive) { actStore.withdraw() }
                    .buttonStyle(.bordered)
            }
        }
    }

    private func allow() {
        working = true
        Task {
            let result = await actStore.confirm(offer: offer)
            outcome = result
            fingerprint = ActKeyFingerprint.current()
            working = false
        }
    }
}

/// Presents the grant sheet whenever an offer is pending, once per grant: "Not now" is remembered,
/// since the primary may send the same offer again when the device reconnects.
struct ActGrantPresenter: ViewModifier {
    @ObservedObject var actStore: DeviceActStore
    let kindName: String
    @State private var dismissedGrants: Set<String> = []

    func body(content: Content) -> some View {
        content.sheet(isPresented: Binding(
            get: { offer != nil },
            set: { if !$0, let id = actStore.actionableOffer?.grantId { dismissedGrants.insert(id) } }
        )) {
            if let offer {
                ActGrantSheet(actStore: actStore, offer: offer, kindName: kindName) {
                    dismissedGrants.insert(offer.grantId)
                }
            }
        }
    }

    private var offer: DeviceActStore.PendingOffer? {
        guard let offer = actStore.actionableOffer, !dismissedGrants.contains(offer.grantId) else { return nil }
        return offer
    }
}

/// The key-mismatch alarm, shown across the app: another device confirmed this device's grant.
struct ActAlarmBanner: View {
    @ObservedObject var actStore: DeviceActStore

    var body: some View {
        if actStore.alert == .keyMismatch {
            VStack(alignment: .leading, spacing: 6) {
                Label(ActCopy.anotherDeviceConfirmed, systemImage: "exclamationmark.triangle.fill")
                    .font(.caption.weight(.semibold))
                if actStore.offersWithdraw {
                    Button(ActGrantCopy.withdraw, role: .destructive) { actStore.withdraw() }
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
            if let fingerprint = ActKeyFingerprint.current() {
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
            if actStore.tier == .act || actStore.offersWithdraw {
                Button(ActGrantCopy.withdraw, role: .destructive) { actStore.withdraw() }
            }
        }
    }
}
