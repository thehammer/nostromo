import SwiftUI

/// The Device activity table (R7): what devices did on this Mac's sessions, newest first, narrowed by
/// device. Read-only; refreshed on open and every 10 seconds while the Devices window is visible. Never shows
/// message text. It says "none" only when the log was read and holds nothing: a log that could not be read,
/// or that this Mac does not keep, says so.
struct DeviceActivityView: View {
    @ObservedObject var model: DeviceAdminModel
    /// Whether the Devices window can be seen (open, not minimised, not covered). Polling stops when it is not.
    var windowVisible = true
    @State private var poller: ActivityPoller?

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
            if let line = DeviceActivityFormat.statusLine(for: model.activityLoad) {
                Text(line).foregroundColor(model.activityLoad == .couldNotRead ? .red : .secondary)
            }
            let rows = model.visibleActivityRows
            if rows.isEmpty {
                if model.activityLoad == .loaded { Text(DeviceAdminCopy.activityEmpty).foregroundColor(.secondary) }
                Spacer()
            } else {
                Table(rows) {
                    TableColumn("Time") { Text(DeviceActivityFormat.time($0.entry.ts)) }.width(min: 110, ideal: 130)
                    TableColumn("Device") { Text($0.entry.deviceName) }
                    TableColumn("Focus") { Text(DeviceActivityFormat.focus($0.entry)) }
                    TableColumn("Kind") { Text(DeviceAdminCopy.activityKind($0.entry)) }
                    TableColumn("Result") { Text(DeviceAdminCopy.activityResult($0.entry)) }
                }
            }
        }
        .onAppear {
            let shown = model
            shown.requestActivity()
            let p = ActivityPoller { [weak shown] in shown?.requestActivity() }
            p.setVisible(windowVisible)
            poller = p
        }
        .onDisappear { poller?.setVisible(false); poller = nil }
        .onChange(of: windowVisible) { _, visible in poller?.setVisible(visible) }
    }
}

/// Re-reads the log every 10 seconds, but only while `setVisible(true)`: a closed window (it is not released)
/// must not keep reading up to 500 lines of a file capped at 64 MiB.
final class ActivityPoller {
    static let interval: TimeInterval = 10
    private var timer: Timer?
    private let tick: () -> Void
    private let makeTimer: (TimeInterval, @escaping () -> Void) -> Timer

    /// `makeTimer` is a seam for tests; it returns a scheduled repeating timer.
    init(makeTimer: @escaping (TimeInterval, @escaping () -> Void) -> Timer = { interval, work in
            Timer.scheduledTimer(withTimeInterval: interval, repeats: true) { _ in work() }
         },
         tick: @escaping () -> Void) {
        self.makeTimer = makeTimer
        self.tick = tick
    }

    var isPolling: Bool { timer != nil }

    func setVisible(_ visible: Bool) {
        if visible, timer == nil {
            timer = makeTimer(Self.interval, tick)
        } else if !visible {
            timer?.invalidate()
            timer = nil
        }
    }

    deinit { timer?.invalidate() }
}

/// Whether the Devices window can be seen, kept by its controller.
final class DevicesWindowState: ObservableObject {
    @Published var visible = false
}

enum DeviceActivityFormat {
    private static let formatter: DateFormatter = {
        let f = DateFormatter()
        f.dateFormat = "MMM d, h:mm a"
        return f
    }()

    /// Local time, e.g. `Dec 2, 2:47 PM`. One formatter for every cell (building one costs more than the cell).
    static func time(_ date: Date, timeZone: TimeZone = .current) -> String {
        formatter.timeZone = timeZone
        return formatter.string(from: date)
    }

    /// The focus's label, else its tag, else the host.
    static func focus(_ entry: DeviceActivityEntryWire) -> String {
        if let label = entry.focusLabel, !label.isEmpty { return label }
        return entry.tag.isEmpty ? entry.host : entry.tag
    }

    /// The line above the table, or nil when the log was read (the table or "No device activity" says the rest).
    static func statusLine(for load: DeviceAdminModel.ActivityLoad) -> String? {
        switch load {
        case .notAsked, .loaded: return nil
        case .notAvailable: return DeviceAdminCopy.activityNotAvailable
        case .couldNotRead: return DeviceAdminCopy.activityCouldNotRead
        }
    }
}
