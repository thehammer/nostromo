// THROWAWAY SPIKE — never merged.
import SwiftUI
import WatchKit

enum DeviceProbe {
    static func collect() -> DeviceInfo {
        var size = 0
        sysctlbyname("hw.machine", nil, &size, nil, 0)
        var buf = [CChar](repeating: 0, count: max(size, 1))
        sysctlbyname("hw.machine", &buf, &size, nil, 0)
        let dev = WKInterfaceDevice.current()
        let bounds = dev.screenBounds
        var info = DeviceInfo()
        info.watchOS = dev.systemVersion
        info.model = String(cString: buf)
        info.screenWidthPt = bounds.width
        info.screenHeightPt = bounds.height
        info.wristLocation = dev.wristLocation == .left ? "left" : "right"
        if #available(watchOS 11, *) { info.handGestureShortcutSupported = true }
        return info
    }
}
