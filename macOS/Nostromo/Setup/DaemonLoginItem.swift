import Foundation
import ServiceManagement

/// Where the bundled launch agent stands, in the terms the first-run window needs.
enum LoginItemStatus: Equatable {
    case notRegistered
    case requiresApproval
    case enabled
}

/// The bundled launch agent (`Contents/Library/LaunchAgents/dev.nostromo.nostromd.app.plist`).
/// A thin seam over `SMAppService` so the first-run and uninstall logic can be tested with a fake.
protocol DaemonLoginItem {
    var status: LoginItemStatus { get }
    func register() throws
    func unregister() throws
    func openLoginItemsSettings()
}

enum DaemonLoginItemConstants {
    static let plistName = "dev.nostromo.nostromd.app.plist"
    /// The bundled agent's launchd label; the from-source agent is `dev.nostromo.nostromd`.
    static let label = "dev.nostromo.nostromd.app"
    static let flavorInfoKey = "NostromoBuildFlavor"

    /// A distributed build (Release configuration) says so in its Info.plist; a from-source build does not.
    static func isDistributedBuild(_ bundle: Bundle = .main) -> Bool {
        bundle.object(forInfoDictionaryKey: flavorInfoKey) as? String == "distributed"
    }
}

struct SMAppServiceLoginItem: DaemonLoginItem {
    private var service: SMAppService { SMAppService.agent(plistName: DaemonLoginItemConstants.plistName) }

    var status: LoginItemStatus {
        switch service.status {
        case .enabled: return .enabled
        case .requiresApproval: return .requiresApproval
        default: return .notRegistered
        }
    }

    func register() throws { try service.register() }
    func unregister() throws { try service.unregister() }
    func openLoginItemsSettings() { SMAppService.openSystemSettingsLoginItems() }
}
