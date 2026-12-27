// The Fred archive consent flow, without any UI: when archive is allowed, what
// the consent sheet shows, and the words the sheet, the Inbox menu and the
// archive gestures share.

/// What the daemon reports about archiving, independent of wire names.
public enum FredArchiveCapability: Equatable {
    /// An older daemon that cannot archive.
    case unsupported
    /// Read-only.
    case off
    /// A grant is in progress. The device-code prompt travels separately.
    case signingIn
    case on
    /// The grant was declined or failed.
    case failed
    case adminApprovalRequired
}

/// Whether an archive gesture or menu item can act right now.
public enum FredArchiveAvailability: Equatable {
    case available
    case needsPermission
    case disconnected
    case unsupported

    public static func derive(capability: FredArchiveCapability, isConnected: Bool) -> Self {
        guard isConnected else { return .disconnected }
        switch capability {
        case .unsupported: return .unsupported
        case .on: return .available
        case .off, .signingIn, .failed, .adminApprovalRequired: return .needsPermission
        }
    }

    public var tooltip: String? {
        switch self {
        case .needsPermission: return "Needs permission to change your mailbox"
        case .disconnected: return "Not connected to nostromd"
        case .available, .unsupported: return nil
        }
    }
}

/// State of the consent sheet.
public struct FredArchiveConsentModel {
    public enum Phase: Equatable {
        case asking
        /// Grant was pressed, or a sign-in is in progress.
        case waiting
        case staysOff
        case needsAdmin
        case granted
    }

    public private(set) var phase: Phase

    /// The latest capability the daemon reported.
    private var capability: FredArchiveCapability
    /// What was current when Grant was pressed. Repeats of it are old news and
    /// must not end the wait; cleared once the daemon reports something else.
    private var staleCapability: FredArchiveCapability?
    /// `off` ends the wait only after a sign-in was seen.
    private var sawSigningIn: Bool

    public init(capability: FredArchiveCapability) {
        self.capability = capability
        sawSigningIn = capability == .signingIn
        phase = sawSigningIn ? .waiting : .asking
    }

    public func canGrant(isConnected: Bool) -> Bool {
        phase == .asking && isConnected
    }

    public mutating func grantPressed(isConnected: Bool) {
        guard canGrant(isConnected: isConnected) else { return }
        staleCapability = capability
        phase = .waiting
    }

    public mutating func notNowPressed() {
        guard phase == .asking else { return }
        phase = .staysOff
    }

    public mutating func cancelPressed() {
        guard phase == .waiting else { return }
        phase = .staysOff
    }

    public mutating func update(capability: FredArchiveCapability) {
        self.capability = capability
        guard phase != .staysOff else { return }

        if capability == .on {
            phase = .granted
            return
        }
        if capability == .signingIn, phase == .asking {
            phase = .waiting
        }
        guard phase == .waiting, capability != staleCapability else { return }
        staleCapability = nil

        switch capability {
        case .signingIn: sawSigningIn = true
        case .failed: phase = .staysOff
        case .adminApprovalRequired: phase = .needsAdmin
        case .off: if sawSigningIn { phase = .staysOff }
        case .on, .unsupported: break
        }
    }
}

/// User-facing words for the consent flow.
public enum FredArchiveWording {
    public static let whatChanges = "Today Nostromo can read your mail and calendar and can't change anything. If you grant permission, it can move a single message from your Inbox to your Archive folder, and back within 5 seconds, when you ask it to with a gesture in the Mac app. Nothing else."

    public static let grantPermission = "Grant permission"
    public static let notNow = "Not now"
    public static let cancel = "Cancel"
    public static let close = "Close"

    public static let enableArchive = "Enable archive"
    public static let turnOffArchive = "Turn off archive"

    public static let staysOff = "Archive stays off. Nostromo can still read your mail."
    public static let needsAdmin = "Your Microsoft 365 admin has to approve this permission for Nostromo."
    public static let revokeHelp = "Turn off archive stops Nostromo from using this permission. To remove it at Microsoft too, go to myapps.microsoft.com, open the menu on the app you registered for Nostromo, choose Manage your application, then revoke its permissions. If an admin approved it, ask the admin."
}
