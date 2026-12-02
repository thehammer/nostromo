import SwiftUI

/// The Device activity table (R7): what devices did on this Mac's sessions, newest first, narrowed by
/// device. Read-only; refreshed on open and every 10 seconds while visible. Never shows message text.
struct DeviceActivityView: View {
    @ObservedObject var model: DeviceAdminModel

    private static let refresh = Timer.publish(every: 10, on: .main, in: .common).autoconnect()

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Picker("Device", selection: $model.activityFilter) {
                    Text("All devices").tag(String?.none)
                    ForEach(model.activityDevices) { Text($0.name).tag(String?.some($0.id)) }
                }
                .frame(maxWidth: 260)
                Spacer()
            }
            if model.visibleActivity.isEmpty {
                Text(DeviceAdminCopy.activityEmpty).foregroundColor(.secondary)
                Spacer()
            } else {
                Table(model.visibleActivity) {
                    TableColumn("Time") { Text(DeviceActivityFormat.time($0.ts)) }.width(min: 110, ideal: 130)
                    TableColumn("Device") { Text($0.deviceName) }
                    TableColumn("Focus") { Text(DeviceActivityFormat.focus($0)) }
                    TableColumn("Kind") { Text(DeviceAdminCopy.activityKind($0.kind)) }
                    TableColumn("Result") { Text(DeviceAdminCopy.activityResult($0)) }
                }
            }
        }
        .onAppear { model.requestActivity() }
        .onReceive(Self.refresh) { _ in model.requestActivity() }
    }
}

enum DeviceActivityFormat {
    /// Local time, e.g. `Dec 2, 2:47 PM`.
    static func time(_ date: Date, timeZone: TimeZone = .current) -> String {
        let f = DateFormatter()
        f.timeZone = timeZone
        f.dateFormat = "MMM d, h:mm a"
        return f.string(from: date)
    }

    /// The focus's label, else its tag, else the host.
    static func focus(_ entry: DeviceActivityEntryWire) -> String {
        if let label = entry.focusLabel, !label.isEmpty { return label }
        return entry.tag.isEmpty ? entry.host : entry.tag
    }
}
