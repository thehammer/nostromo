import SwiftUI

/// The Apple TV parts of the Devices window: the requests waiting for a code, and what each TV may show.
/// The daemon enforces every rule (the code is required, a TV stays View); these views only say and send.

/// "Waiting to pair": one row per open request, with the code field and the server key to compare.
struct TvWaitingSection: View {
    @ObservedObject var model: DeviceAdminModel
    let gesture: () -> HumanGestureVerdict

    var body: some View {
        Section("Waiting to pair") {
            ForEach(model.tvRequests) { request in
                TvRequestRow(request: request, canAct: model.canPair,
                             approve: { code in model.approveTv(code: code, gesture: gesture()) },
                             deny: { code in model.denyTv(code: code, gesture: gesture()) })
            }
            Text(DeviceAdminCopy.tvCheckKey(model.serverFingerprint))
                .font(.subheadline.monospaced()).foregroundColor(.secondary)
                .fixedSize(horizontal: false, vertical: true).textSelection(.enabled)
            if let notice = model.tvNotice {
                Text(notice).font(.footnote).foregroundColor(.red).fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}

private struct TvRequestRow: View {
    let request: DeviceTvRequestWire
    let canAct: Bool
    let approve: (String) -> Void
    let deny: (String) -> Void
    @State private var code = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            TimelineView(.periodic(from: .now, by: 15)) { context in
                Text("\(DeviceAdminCopy.tvRequestTitle(name: request.name)) \u{00B7} "
                     + DeviceAdminCopy.tvExpires(until: request.expiresAt, now: context.date))
                    .font(.headline)
            }
            HStack {
                TextField("Six-digit code", text: $code)
                    .font(.system(.body, design: .monospaced))
                    .frame(width: 140)
                    .onChange(of: code) { _, new in code = String(new.filter { $0.isASCII && $0.isNumber }.prefix(6)) }
                    .onSubmit { approve(code) }
                Button("Approve") { approve(code) }.disabled(!canAct || code.count != 6)
                Button("Deny") { deny(code) }.disabled(!canAct || code.count != 6)
            }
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

    private var profile: DeviceTvProfileWire? { model.tvProfiles[device.id] }

    var body: some View {
        DisclosureGroup("What this TV shows", isExpanded: $expanded) {
            if let profile {
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(profile.hosts, id: \.host) { host in hostRow(host) }
                    if !profile.focuses.isEmpty { Text("Focus overrides").font(.subheadline).foregroundColor(.secondary) }
                    ForEach(profile.focuses, id: \.key) { focus in focusRow(focus) }
                    addFocus(hosts: profile.hosts.map(\.host))
                    if let notice = model.tvProfileNotice {
                        Text(notice).font(.footnote).foregroundColor(.red)
                    }
                }
            } else {
                Text("Loading\u{2026}").foregroundColor(.secondary)
            }
        }
        .onChange(of: expanded) { _, open in if open { model.requestTvProfile(deviceId: device.id) } }
        // After a reconnect the profile was forgotten: ask again while the section is open.
        .onChange(of: model.connected) { _, up in if up && expanded { model.requestTvProfile(deviceId: device.id) } }
    }

    private func levelPicker(_ level: String, set: @escaping (String) -> Void) -> some View {
        Picker("", selection: Binding(get: { level }, set: set)) {
            ForEach(tvLevels, id: \.self) { Text(DeviceAdminCopy.tvLevelLabel($0)).tag($0) }
        }
        .pickerStyle(.segmented).labelsHidden().frame(maxWidth: 300)
        .disabled(!model.canPair)
    }

    private func hostRow(_ host: TvHostLevelWire) -> some View {
        HStack {
            Text(host.isDefault ? "\(host.host) (default)" : host.host)
            Spacer()
            levelPicker(host.level) { model.setTvLevel(deviceId: device.id, host: host.host, tag: nil, level: $0, gesture: gesture()) }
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
            levelPicker(focus.level) {
                model.setTvLevel(deviceId: device.id, host: focus.host, tag: focus.tag, level: $0, gesture: gesture())
            }
            Button("Remove") {
                model.setTvLevel(deviceId: device.id, host: focus.host, tag: focus.tag, level: nil, gesture: gesture())
            }
        }
    }

    private func addFocus(hosts: [String]) -> some View {
        HStack {
            TextField("Host", text: $newHost).frame(width: 90)
            TextField("Focus tag", text: $newTag).frame(width: 110)
            Picker("", selection: $newLevel) {
                ForEach(tvLevels, id: \.self) { Text(DeviceAdminCopy.tvLevelLabel($0)).tag($0) }
            }.labelsHidden().frame(width: 100)
            Button("Add") {
                let host = newHost.isEmpty ? (hosts.first ?? "") : newHost
                model.setTvLevel(deviceId: device.id, host: host, tag: newTag, level: newLevel, gesture: gesture())
                newTag = ""
            }
            .disabled(!model.canPair || newTag.isEmpty || (newHost.isEmpty && hosts.isEmpty))
        }
    }
}

private extension TvFocusLevelWire {
    var key: String { host + "/" + tag }
}
