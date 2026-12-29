import AppKit
import SwiftUI
import NostromoKit

/// The gesture check of the device windows' own controls. The event a control acts on must belong to the
/// control's window: a SwiftUI `.alert`, `.sheet` or popover is a window of its own, and a click there is
/// refused as "not a user event", so a confirmation shown that way never acts. Confirm inside the window.
enum DeviceWindowGesture {
    static func verdict(in window: NSWindow?, event: NSEvent?) -> HumanGestureVerdict {
        guard let view = window?.contentView else { return .refused(reason: .notAUserEvent) }
        return HumanGesture.permit(event, control: view)
    }
}

/// Devices…: the paired phones and iPads, with Revoke… and the revoked ones below.
final class DevicesWindowController: NSWindowController {
    private let model: DeviceAdminModel
    private let currentEvent: () -> NSEvent?
    private let visibility = DevicesWindowState()
    private var observers: [NSObjectProtocol] = []

    /// `currentEvent` is the input behind a control's action; a test supplies its own.
    init(model: DeviceAdminModel, currentEvent: @escaping () -> NSEvent? = { NSApp.currentEvent }) {
        self.model = model
        self.currentEvent = currentEvent
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 520, height: 440),
                              styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
        window.title = "Devices"
        window.isReleasedWhenClosed = false
        super.init(window: window)
        window.contentView = NSHostingView(rootView: DevicesView(model: model, visibility: visibility, gesture: { [weak self] in
            self?.gesture() ?? .refused(reason: .notAUserEvent)
        }))
        window.center()
        // The window is never released, so closing it must stop what only matters while it is seen.
        let center = NotificationCenter.default
        for name in [NSWindow.willCloseNotification, NSWindow.didMiniaturizeNotification,
                     NSWindow.didDeminiaturizeNotification, NSWindow.didChangeOcclusionStateNotification] {
            observers.append(center.addObserver(forName: name, object: window, queue: .main) { [weak self] note in
                guard let self, let window = self.window else { return }
                self.visibility.visible = note.name != NSWindow.willCloseNotification
                    && window.isVisible && !window.isMiniaturized && window.occlusionState.contains(.visible)
            })
        }
    }

    deinit { observers.forEach(NotificationCenter.default.removeObserver) }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    /// Whether the input behind the control being pressed was a person's own, in this window.
    func gesture() -> HumanGestureVerdict {
        DeviceWindowGesture.verdict(in: window, event: currentEvent())
    }

    func present() {
        model.requestList()
        model.requestAcceptances()
        ActivationAudit.note("devices:menu-open")
        NSApp.activate(ignoringOtherApps: true)
        ActivationAudit.note("devices:menu-open-front")
        window?.makeKeyAndOrderFront(nil)
        visibility.visible = true
    }
}

struct DevicesView: View {
    @ObservedObject var model: DeviceAdminModel
    @ObservedObject var visibility = DevicesWindowState()
    let gesture: () -> HumanGestureVerdict
    /// The device whose Revoke… was pressed: its row shows the confirmation (inside this window).
    @State private var pendingRevoke: String?
    @State private var tab: Tab = .devices

    enum Tab: String, CaseIterable, Identifiable {
        case devices = "Devices", activity = "Device activity"
        var id: String { rawValue }
    }

    private var banner: String? {
        switch model.adminAvailability {
        case .serverUnreachable, .daemonNotRunning: return DeviceAdminCopy.unreachableList
        case .readOnly: return DeviceAdminCopy.readOnly
        case .off: return DeviceAdminCopy.off
        case .available, .revokeOnly: return nil
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if let security = model.uplinkSecurity, let line = DeviceAdminCopy.uplinkSecurityLine(security) {
                Text(line)
                    .font(.callout)
                    .foregroundColor(security.uplinkSecurity == .pinned ? .secondary : .orange)
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
            }
            if let banner { Text(banner).foregroundColor(.secondary) }
            if model.adminAvailability == .serverUnreachable || model.adminAvailability == .daemonNotRunning,
               model.hasList {
                Text("Showing the last list received. It may be out of date.").font(.footnote).foregroundColor(.secondary)
            }
            if let notice = model.gestureNotice { Text(notice).font(.footnote).foregroundColor(.red) }
            if model.adminAvailability == .off {
                Spacer()
            } else {
                Picker("", selection: $tab) {
                    ForEach(Tab.allCases) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.segmented).labelsHidden()
                switch tab {
                case .devices: list
                case .activity: DeviceActivityView(model: model, windowVisible: visibility.visible)
                }
            }
        }
        .padding(16)
        .frame(minWidth: 480, minHeight: 320)
    }

    /// The Revoke confirmation, a row of this window (not an alert: see `DeviceWindowGesture`). Its Revoke
    /// button is the control the gesture check runs on.
    private func confirmation(for device: DeviceSummary) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(DeviceAdminCopy.revokeConfirmation(name: device.name)).fixedSize(horizontal: false, vertical: true)
            HStack {
                Button("Revoke") {
                    let verdict = gesture()
                    pendingRevoke = nil
                    model.revoke(deviceId: device.id, gesture: verdict)
                }
                Button("Cancel") { pendingRevoke = nil }.keyboardShortcut(.cancelAction)
            }
        }
    }

    private var list: some View {
        List {
            if !model.tvRequests.isEmpty { TvWaitingSection(model: model, gesture: gesture) }
            Section("Paired") {
                if model.activeDevices.isEmpty { Text("No devices are paired.").foregroundColor(.secondary) }
                ForEach(model.activeDevices) { device in
                    HStack {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(device.name).font(.headline)
                            Text("\(DeviceKindCopy.kindAndConnection(device)) \u{00B7} Paired \(device.pairedAt.formatted(date: .abbreviated, time: .omitted))")
                                .font(.subheadline).foregroundColor(.secondary)
                            Text(DeviceAdminCopy.lastSeen(device)).font(.subheadline).foregroundColor(.secondary)
                            if device.connected, let build = device.clientBuild {
                                Text(build.displayLine).font(.subheadline).foregroundColor(.secondary)
                            }
                            if let seen = device.replacedCredentialSeenAt {
                                Text(DeviceAdminCopy.oldTokenSeen(at: seen, secured: device.isSecured)).font(.subheadline)
                                    .foregroundColor(.orange)
                            }
                            if let status = model.revokeStatus[device.id] {
                                Text(status).font(.subheadline)
                            }
                            if device.canHoldAct { actStatusLine(for: device) }
                            if device.kind == "appletv" { TvProfileDisclosure(model: model, device: device, gesture: gesture) }
                        }
                        Spacer()
                        if device.canHoldAct { actButton(for: device) }
                        Button("Revoke\u{2026}") { pendingRevoke = device.id }
                            .disabled(!model.canRevoke || pendingRevoke == device.id)
                    }
                    if pendingRevoke == device.id { confirmation(for: device) }
                }
            }
            if let acceptances = model.acceptances,
               !(acceptances.pending.isEmpty && acceptances.accepted.isEmpty && model.acceptNotices.isEmpty) {
                acceptSection(acceptances)
            }
            if !model.revokedDevices.isEmpty {
                Section("Revoked") {
                    ForEach(model.revokedDevices) { device in
                        VStack(alignment: .leading, spacing: 2) {
                            Text(device.name)
                            Text(model.revokeStatus[device.id] ?? DeviceAdminCopy.revokedLabel(device))
                                .font(.subheadline).foregroundColor(.secondary)
                        }
                    }
                }
            }
        }
    }

    // MARK: Act

    /// The device's Act state, one line. The countdown ticks once a second.
    @ViewBuilder
    private func actStatusLine(for device: DeviceSummary) -> some View {
        TimelineView(.periodic(from: .now, by: 1)) { _ in
            switch model.actStatus(of: device) {
            case .watch: EmptyView()
            case .pending(let remaining):
                Text(DeviceAdminCopy.waitingToConfirm(name: device.name, remaining: remaining))
                    .font(.subheadline)
            case .stopping:
                Text(DeviceAdminCopy.stopping).font(.subheadline)
            case .act(let fingerprint):
                Text(DeviceAdminCopy.canAct(fingerprint: fingerprint)).font(.subheadline)
            case .lapsed:
                Text(DeviceAdminCopy.notConfirmed).font(.subheadline).foregroundColor(.orange)
            case .contested:
                Text(DeviceAdminCopy.contested).font(.subheadline).foregroundColor(.orange)
            case .badProofs:
                Text(DeviceAdminCopy.badProofs).font(.subheadline).foregroundColor(.orange)
            }
        }
    }

    /// "Allow <device> to act" (only at admin level `full`) or "Stop <device> acting" (from `revoke_only`).
    @ViewBuilder
    private func actButton(for device: DeviceSummary) -> some View {
        switch model.actStatus(of: device) {
        case .act, .pending:
            Button(DeviceAdminCopy.stopActing(name: device.name)) {
                model.withdrawAct(deviceId: device.id, gesture: gesture())
            }
            .disabled(!model.canWithdraw)
        case .stopping:
            Button(DeviceAdminCopy.stopActing(name: device.name)) {}.disabled(true)
        case .watch, .lapsed, .contested, .badProofs:
            if model.canRaise(device) {
                Button(DeviceAdminCopy.allowToAct(name: device.name)) {
                    model.raiseAct(deviceId: device.id, gesture: gesture())
                }
            }
        }
    }

    /// Devices that asked to send to this Mac's sessions, and the ones it accepts. The fingerprint is what
    /// the person compares with the one on the device before accepting.
    private func acceptSection(_ acceptances: DeviceActAcceptancesWire) -> some View {
        Section("Devices that want to send here") {
            if let notice = model.acceptNotice { Text(notice).font(.footnote).foregroundColor(.red) }
            ForEach(acceptances.pending) { entry in
                AcceptRow(entry: entry, host: DeviceAdminCopy.thisHostName,
                          similar: model.similarDeviceName(for: entry),
                          notice: model.acceptNotices[entry.deviceId],
                          accept: { model.accept(deviceId: entry.deviceId, keyId: entry.keyId, gesture: gesture()) },
                          retry: { retry in model.retryAccept(retry, gesture: gesture()) })
                    // The key is part of the row's identity: a changed key is a different row (and starts disarmed).
                    .id(entry.id)
            }
            ForEach(acceptances.accepted) { entry in
                VStack(alignment: .leading, spacing: 4) {
                    HStack {
                        Text(entry.name).font(.headline)
                        Spacer()
                        Button(DeviceAdminCopy.stopAccepting) {
                            model.stopAccepting(deviceId: entry.deviceId, gesture: gesture())
                        }
                    }
                    Text(DeviceAdminCopy.key(DeviceAdminCopy.fingerprintText(entry.fingerprint)))
                        .font(.system(.subheadline, design: .monospaced)).foregroundColor(.secondary)
                    Text(DeviceAdminCopy.acceptedOn(host: DeviceAdminCopy.thisHostName))
                        .font(.footnote).foregroundColor(.secondary)
                    noticeLine(model.acceptNotices[entry.deviceId])
                }
            }
            // A change this Mac could not save, or a refusal, for a device that has no row now.
            ForEach(orphanNotices(acceptances), id: \.key) { _, notice in noticeLine(notice) }
        }
    }

    private func orphanNotices(_ acceptances: DeviceActAcceptancesWire) -> [(key: String, value: DeviceAdminModel.ActNotice)] {
        let shown = Set(acceptances.accepted.map(\.deviceId)).union(acceptances.pending.map(\.deviceId))
        return model.acceptNotices.filter { !shown.contains($0.key) }.sorted { $0.key < $1.key }
    }

    @ViewBuilder
    private func noticeLine(_ notice: DeviceAdminModel.ActNotice?) -> some View {
        if let notice {
            Text(notice.text).font(.footnote).foregroundColor(.red).fixedSize(horizontal: false, vertical: true)
        }
    }
}

/// How long an accept row's button stays disabled after the row appears. Rows are replaced when a device's
/// key changes, and a click aimed at the old row must not land on the new one.
final class AcceptArming: ObservableObject {
    static let delay: TimeInterval = 1.0
    @Published private(set) var armed = false

    /// The row appeared: disarm, and arm again after `delay` (`schedule` is a seam for tests).
    func appear(schedule: (TimeInterval, @escaping () -> Void) -> Void = { delay, work in
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
    }) {
        armed = false
        generation += 1
        let mine = generation
        schedule(Self.delay) { [weak self] in
            guard let self, self.generation == mine else { return }
            self.armed = true
        }
    }

    private var generation = 0
}

/// One device waiting to be accepted: the key on its own line, and a button that only works a moment after
/// the row appears.
struct AcceptRow: View {
    let entry: DeviceActEntryWire
    let host: String
    let similar: String?
    let notice: DeviceAdminModel.ActNotice?
    let accept: () -> Void
    let retry: (DeviceAdminModel.ActNotice.Retry) -> Void
    @StateObject private var arming = AcceptArming()

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(DeviceAdminCopy.letSend(name: entry.name, host: host)).font(.headline)
            Text(DeviceAdminCopy.key(DeviceAdminCopy.fingerprintText(entry.fingerprint)))
                .font(.system(.subheadline, design: .monospaced))
            Text("Check it matches Settings \u{203A} Sending on the iPhone.").font(.subheadline).foregroundColor(.secondary)
            if let similar {
                Text(DeviceAdminCopy.similarName(similar)).font(.subheadline).foregroundColor(.orange)
            }
            HStack {
                if let notice {
                    Text(notice.text).font(.footnote).foregroundColor(.red).fixedSize(horizontal: false, vertical: true)
                    if let r = notice.retry { Button(DeviceAdminCopy.tryAgain) { retry(r) } }
                }
                Spacer()
                Button("Accept", action: accept).disabled(!arming.armed)
            }
        }
        .onAppear { arming.appear() }
    }
}
