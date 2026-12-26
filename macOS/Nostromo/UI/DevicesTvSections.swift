import SwiftUI

/// The Apple TV parts of the Devices window: the requests waiting for a code, and what each TV may show.
/// The daemon enforces every rule (the code is required, a TV stays View); these views only say and send.

/// "Waiting to pair": one row per open request, each with its code field and the server key to compare.
struct TvWaitingSection: View {
    @ObservedObject var model: DeviceAdminModel
    let gesture: () -> HumanGestureVerdict

    var body: some View {
        Section("Waiting to pair") {
            ForEach(model.tvRequests) { request in
                TvRequestRow(model: model, request: request, gesture: gesture)
            }
            if let notice = model.tvNotice {
                Text(notice).font(.footnote).foregroundColor(.red).fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}

/// Only the Approve button approves. Nothing here may submit from the keyboard: that would skip the key check.
private struct TvRequestRow: View {
    @ObservedObject var model: DeviceAdminModel
    let request: DeviceTvRequestWire
    let gesture: () -> HumanGestureVerdict
    @State private var code = ""
    @State private var compared = false

    var body: some View {
        // Ticks so that the row expires while it is on screen.
        TimelineView(.periodic(from: .now, by: 1)) { context in
            content(now: context.date)
        }
    }

    private func content(now: Date) -> some View {
        let controls = TvRequestControls(expiresAt: request.expiresAt, now: now, code: code, canAct: model.canPair,
                                         pending: model.isTvDecisionPending(code: code),
                                         fingerprint: model.serverFingerprint, compared: compared)
        return VStack(alignment: .leading, spacing: 4) {
            Text("\(DeviceAdminCopy.tvRequestTitle(name: request.name)) \u{00B7} "
                 + DeviceAdminCopy.tvExpires(until: request.expiresAt, now: now))
                .font(.headline)
            TextField("Six-digit code", text: $code)
                .font(.system(.body, design: .monospaced))
                .frame(width: 140)
                .onChange(of: code) { _, new in code = String(new.filter { $0.isASCII && $0.isNumber }.prefix(6)) }
                .accessibilityLabel("Six-digit code from \(request.name)")
            Text(DeviceAdminCopy.tvCheckKey(model.serverFingerprint))
                .font(.subheadline.monospaced()).foregroundColor(.secondary)
                .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            if controls.asksKeyComparison {
                Toggle(DeviceAdminCopy.tvKeyCompared, isOn: $compared)
                    .toggleStyle(.checkbox)
                    .disabled(controls.expired)
            }
            HStack {
                Button("Approve") { model.approveTv(code: code, gesture: gesture()) }
                    .disabled(!controls.canApprove)
                    .accessibilityHint(DeviceAdminCopy.tvApproveHint)
                Button("Deny") { model.denyTv(code: code, gesture: gesture()) }
                    .disabled(!controls.canDeny)
            }
            Text(DeviceAdminCopy.tvCodeHint).font(.footnote).foregroundColor(.secondary)
        }
    }
}

private let tvLevels = ["hidden", "counts", "names", "details"]

/// "What this TV shows": a level per host, then focus overrides. Levels are set from here only.
struct TvProfileDisclosure: View {
    @ObservedObject var model: DeviceAdminModel
    let device: DeviceSummary
    let gesture: () -> HumanGestureVerdict
    @State private var expanded = false
    @State private var newHost = ""
    @State private var newTag = ""
    @State private var newLevel = "names"

    private var state: DeviceAdminModel.TvProfileState { model.tvProfileState(deviceId: device.id) }

    var body: some View {
        DisclosureGroup("What this TV shows", isExpanded: $expanded) {
            switch state {
            case .loaded(let profile): levels(profile)
            case .loading: Text("Loading\u{2026}").foregroundColor(.secondary)
            case .notConnected: Text(DeviceAdminCopy.tvNotConnected).foregroundColor(.secondary)
            case .notPrimary: Text(DeviceAdminCopy.tvLevelsOnPrimary).foregroundColor(.secondary)
            }
        }
        .onChange(of: expanded) { _, open in if open { model.requestTvProfile(deviceId: device.id) } }
        // Once back in reach (the profile was forgotten), ask again while the section is open.
        .onChange(of: state == .notConnected) { _, away in
            if !away && expanded { model.requestTvProfile(deviceId: device.id) }
        }
    }

    private func levels(_ profile: DeviceTvProfileWire) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            ForEach(profile.hosts, id: \.host) { host in hostRow(host) }
            if !profile.focuses.isEmpty { Text("Focus overrides").font(.subheadline).foregroundColor(.secondary) }
            ForEach(profile.focuses, id: \.key) { focus in focusRow(focus) }
            addFocus(hosts: profile.hosts.map(\.host))
            if let notice = model.tvProfileNotices[device.id] {
                Text(notice).font(.footnote).foregroundColor(.red).fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    private func levelPicker(for subject: String, _ level: String, set: @escaping (String) -> Void) -> some View {
        Picker("Level for \(subject)", selection: Binding(get: { level }, set: set)) {
            ForEach(tvLevels, id: \.self) { Text(DeviceAdminCopy.tvLevelLabel($0)).tag($0) }
        }
        .pickerStyle(.segmented).labelsHidden().frame(maxWidth: 300)
        .disabled(!model.canPair)
    }

    private func hostRow(_ host: TvHostLevelWire) -> some View {
        HStack {
            Text(host.isDefault ? "\(host.host) (default: \(DeviceAdminCopy.tvLevelLabel(host.level)))" : host.host)
            Spacer()
            levelPicker(for: host.host, host.level) {
                model.setTvLevel(deviceId: device.id, host: host.host, tag: nil, level: $0, gesture: gesture())
            }
            if !host.isDefault {
                Button("Use default") {
                    model.setTvLevel(deviceId: device.id, host: host.host, tag: nil, level: nil, gesture: gesture())
                }
            }
        }
    }

    private func focusRow(_ focus: TvFocusLevelWire) -> some View {
        HStack {
            Text("\(focus.host) / \(focus.tag)")
            Spacer()
            levelPicker(for: "\(focus.host) / \(focus.tag)", focus.level) {
                model.setTvLevel(deviceId: device.id, host: focus.host, tag: focus.tag, level: $0, gesture: gesture())
            }
            Button("Remove") {
                model.setTvLevel(deviceId: device.id, host: focus.host, tag: focus.tag, level: nil, gesture: gesture())
            }
        }
    }

    private func addFocus(hosts: [String]) -> some View {
        let host = hosts.contains(newHost) ? newHost : hosts.first ?? ""
        return HStack {
            Picker("Host for the new override", selection: Binding(get: { host }, set: { newHost = $0 })) {
                ForEach(hosts, id: \.self) { Text($0).tag($0) }
            }.labelsHidden().frame(width: 120)
            TextField("Focus tag", text: $newTag).frame(width: 110)
                .accessibilityLabel("Focus tag for the new override")
            Picker("Level for the new override", selection: $newLevel) {
                ForEach(tvLevels, id: \.self) { Text(DeviceAdminCopy.tvLevelLabel($0)).tag($0) }
            }.labelsHidden().frame(width: 100)
            Button("Add") {
                model.setTvLevel(deviceId: device.id, host: host, tag: newTag, level: newLevel, gesture: gesture())
                newTag = ""
            }
            .disabled(!model.canPair || newTag.isEmpty || hosts.isEmpty)
        }
    }
}

private extension TvFocusLevelWire {
    var key: String { host + "/" + tag }
}
