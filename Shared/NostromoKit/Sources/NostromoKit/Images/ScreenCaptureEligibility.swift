// NostromoKit — ScreenCaptureEligibility.swift
//
// When the app may offer to send its own screen to a session (phone-send-screen, part 3), and where
// it may be sent. Pure: no UIKit, no conditionals. `ScreenCaptureEligibility.allows` is the ONE rule;
// the app asks it when the operator takes an iOS screenshot and captures nothing when it says no.
//
// What the rule protects: a work Mac's content (metadata only, by its egress profile), and Fred's and
// Teri's tabs (work mail, calendar and tickets) never leave this phone in a picture, whatever the
// egress says. Nothing here sends anything.

import Foundation

/// One of the primary's tabs that is not a list of Macs' rows.
public enum PrimaryTab: Equatable, Sendable {
    case perri
    case fred
    case teri
}

/// A host whose content a screen shows, by IDENTITY: the primary is the primary, never a display label
/// ("This Mac" is the app's label for it and says nothing to an agent on another host); a satellite is
/// its host name.
public enum ShownHost: Hashable, Sendable {
    case primary
    case satellite(String)
}

/// What a root view of the app is showing, as it reports it for the eligibility rule.
public enum VisibleScreen: Equatable, Sendable {
    /// A session's chat on `host`.
    case chat(host: String)
    /// A list (Sessions, Queue, Perri): the satellites whose rows it shows under the current `HostScope`
    /// (by host name), and whether it shows the primary's own rows.
    case list(hosts: Set<String>, includesPrimary: Bool = false)
    case primaryTab(PrimaryTab)
    case settings
    /// A screen that shows no host's content (pairing, a notice).
    case other

    /// Perri's own queue is the primary's; any satellite's rows shown make it a list of those hosts.
    public static func perri(satellites: Set<String>, primaryHasContent: Bool) -> VisibleScreen {
        satellites.isEmpty ? .primaryTab(.perri) : .list(hosts: satellites, includesPrimary: primaryHasContent)
    }

    /// The hosts whose content this screen shows.
    fileprivate var hosts: Set<ShownHost> {
        switch self {
        case .chat(let host): return [.satellite(host)]
        case .list(let hosts, let includesPrimary):
            return Set(hosts.map(ShownHost.satellite)).union(includesPrimary ? [.primary] : [])
        case .primaryTab, .settings, .other: return []
        }
    }
}

public enum ScreenCaptureEligibility {

    /// The hosts whose content `screens` show together: what a picture of them is said to show
    /// (`SourceHostLine`). A screen that reports no host (Settings, Fred, Teri, a notice, a Queue
    /// with no host rows) adds none.
    public static func shownHosts(of screens: [VisibleScreen]) -> Set<ShownHost> {
        screens.reduce(into: Set<ShownHost>()) { $0.formUnion($1.hosts) }
    }

    /// Whether this phone can send a picture into a session at all: it holds Act, the primary lists
    /// the picture feature, and at least one personal host is known.
    public static func actAvailable(canAct: Bool, primaryServesImages: Bool, personalHostKnown: Bool) -> Bool {
        canAct && primaryServesImages && personalHostKnown
    }

    /// Whether a prompt the screen must not be photographed under is up: any ONE of these facts is
    /// enough. The app's call site passes every fact from live state (a policy rule keeps it so).
    public static func promptUp(unlocking: Bool, faceIDPromptUp: Bool, grantOffered: Bool,
                                pairingConfirmation: Bool, decisionSheet: Bool, pushItemTapped: Bool,
                                denySheet: Bool = false) -> Bool {
        unlocking || faceIDPromptUp || grantOffered || pairingConfirmation || decisionSheet || pushItemTapped
            || denySheet
    }

    /// Whether THIS window answers a screenshot. The system's notification names no scene, and on an iPad
    /// two windows can both be in front, so one screenshot would raise an offer in each. Only the window
    /// whose scene is in front AND is the key window offers; when no window is key, none does.
    public static func windowMayOffer(sceneInFront: Bool, isKeyWindow: Bool) -> Bool {
        sceneInFront && isKeyWindow
    }

    /// The one rule. True only when ALL of:
    ///   - the setting is on;
    ///   - `actAvailable`;
    ///   - no Act unlock, Face ID prompt, grant, approval reader or other sheet that must not be
    ///     photographed is up (`promptUp`);
    ///   - the screen is not Fred's or Teri's tab;
    ///   - every host whose content the screen shows has `HostEgress.personal` in `hostEgress` (a
    ///     host that is absent, never heard from, is work).
    public static func allows(screen: VisibleScreen, hostEgress: [String: HostEgress], actAvailable: Bool,
                              setting: Bool, promptUp: Bool = false) -> Bool {
        guard setting, actAvailable, !promptUp else { return false }
        if case .primaryTab(let tab) = screen, tab == .fred || tab == .teri { return false }
        return screen.hosts.allSatisfy { host in
            switch host {
            case .primary: return true   // the primary's own content is personal
            case .satellite(let name): return hostEgress[name] == .personal
            }
        }
    }

    /// Every screen in `screens` must allow it (a sheet over a list shows both). With none reported
    /// there is nothing to say it is safe, so the answer is no.
    public static func allows(screens: [VisibleScreen], hostEgress: [String: HostEgress], actAvailable: Bool,
                              setting: Bool, promptUp: Bool = false) -> Bool {
        !screens.isEmpty && screens.allSatisfy {
            allows(screen: $0, hostEgress: hostEgress, actAvailable: actAvailable, setting: setting,
                   promptUp: promptUp)
        }
    }
}

// MARK: - Where it may go

/// A session, by host and tag: the only thing remembered of a send.
public struct SendTarget: Equatable, Hashable, Sendable {
    public let host: String
    public let tag: String

    public init(host: String, tag: String) {
        self.host = host
        self.tag = tag
    }
}

/// A session the screen may be sent to.
public struct SendDestination: Equatable, Identifiable, Sendable {
    public let host: String
    public let tag: String
    /// The focus's name as the Sessions list shows it.
    public let label: String

    public var id: String { "\(host)|\(tag)" }
    public var target: SendTarget { SendTarget(host: host, tag: tag) }

    public init(host: String, tag: String, label: String) {
        self.host = host
        self.tag = tag
        self.label = label
    }
}

public enum SendDestinations {

    /// The sessions the picture may be sent to: on a personal satellite that is connected (the primary's
    /// sessions open their own view, not a chat, and a work Mac's never take Act), listed with a
    /// running session, and only while this device holds Act and the primary serves pictures. The
    /// session last sent to comes first, then the Sessions list's own order.
    public static func list(sections: [FocusHostSection], canAct: Bool, primaryServesImages: Bool,
                            lastSent: SendTarget?) -> [SendDestination] {
        guard canAct, primaryServesImages else { return [] }
        var all: [SendDestination] = []
        for section in sections where !section.host.isPrimary && section.host.egress == .personal
            && section.host.connected {
            for case .focus(let meta, let label, _, _) in section.rows where section.sessions[meta.tag]?.alive == true {
                all.append(SendDestination(host: section.host.name, tag: meta.tag, label: label))
            }
        }
        guard let lastSent, let index = all.firstIndex(where: { $0.target == lastSent }) else { return all }
        all.insert(all.remove(at: index), at: 0)
        return all
    }

    /// The one preselected: the session last sent to, else the session whose chat is open, else none.
    public static func defaultDestination(in list: [SendDestination], lastSent: SendTarget?,
                                          openChat: SendTarget?) -> SendDestination? {
        for candidate in [lastSent, openChat] {
            if let candidate, let match = list.first(where: { $0.target == candidate }) { return match }
        }
        return nil
    }
}

// MARK: - What is remembered

/// The last session this device sent a message to: `host` and `tag` only, never text.
public enum LastSendStore {
    static let hostKey = "nostromo.lastSend.host"
    static let tagKey = "nostromo.lastSend.tag"

    public static func load(from defaults: UserDefaults) -> SendTarget? {
        guard let host = defaults.string(forKey: hostKey), let tag = defaults.string(forKey: tagKey),
              !host.isEmpty, !tag.isEmpty else { return nil }
        return SendTarget(host: host, tag: tag)
    }

    public static func save(_ target: SendTarget, to defaults: UserDefaults) {
        defaults.set(target.host, forKey: hostKey)
        defaults.set(target.tag, forKey: tagKey)
    }

    public static func clear(from defaults: UserDefaults) {
        defaults.removeObject(forKey: hostKey)
        defaults.removeObject(forKey: tagKey)
    }
}

/// Notices a message of one chat reaching Queued or Delivered for the first time. Remembers ids only.
public struct SendReach {
    private var noted: Set<String> = []

    /// `existing`: messages already in the chat when it is first watched; they reached it before.
    public init(existing: [OutgoingMessage] = []) {
        _ = reached(existing)
    }

    /// True when some message in `messages` has just reached Queued or Delivered (and none had before).
    public mutating func reached(_ messages: [OutgoingMessage]) -> Bool {
        var fresh = false
        for message in messages where message.state == .queued || message.state == .delivered {
            if noted.insert(message.id).inserted { fresh = true }
        }
        return fresh
    }
}
