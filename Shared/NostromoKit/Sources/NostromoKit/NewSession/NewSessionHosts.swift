// NostromoKit — NewSessionHosts.swift
//
// Which Macs the New session form lists, and why one of them cannot be picked. Work Macs and the
// primary are never listed: neither takes a session from a device.

import Foundation

public struct NewSessionHost: Equatable, Identifiable {

    public enum Availability: Equatable {
        case eligible
        case away
        /// Its daemon sends no card.
        case needsUpdating
        case switchedOff
        case notAccepted
    }

    public let name: String
    public let availability: Availability

    public var id: String { name }
    public var isEligible: Bool { availability == .eligible }

    public init(name: String, availability: Availability) {
        self.name = name
        self.availability = availability
    }

    /// Why it cannot be picked; nil when it can. `device`: this device's own name.
    public func reason(device: String) -> String? {
        switch availability {
        case .eligible:      return nil
        case .away:          return "Away"
        case .needsUpdating: return "Nostromo needs updating"
        case .switchedOff:   return "New sessions from devices is off"
        case .notAccepted:   return "Has not accepted this \(device)"
        }
    }
}

public enum NewSessionHosts {

    /// `cards` is each Mac's `device_sessions_card`; `accepted` the Macs that accepted this device.
    public static func list(hosts: [HostEntry], cards: [String: DeviceSessionsCardWire],
                            accepted: [String]) -> [NewSessionHost] {
        hosts.compactMap { host -> NewSessionHost? in
            guard !host.isPrimary, host.egress == .personal else { return nil }
            let card = cards[host.name]
            if let card, !card.supported || card.gate == .notPersonal { return nil }
            let availability: NewSessionHost.Availability
            if !host.connected {
                availability = .away
            } else if let card, card.gate != .unknown {
                if card.gate == .switchedOff {
                    availability = .switchedOff
                } else if card.gate == .notAccepted || !accepted.contains(host.name) {
                    availability = .notAccepted
                } else {
                    availability = .eligible
                }
            } else {
                availability = .needsUpdating
            }
            return NewSessionHost(name: host.name, availability: availability)
        }
        .sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }

    /// False only when there is nothing to choose and nothing to explain: one Mac, and it is eligible.
    public static func showsHostRow(_ list: [NewSessionHost]) -> Bool {
        !(list.count == 1 && list[0].isEligible)
    }

    /// The Mac the form starts on: the one last used if it can be picked, else the first that can.
    public static func initialHost(_ list: [NewSessionHost], last: String?) -> String? {
        let eligible = list.filter(\.isEligible)
        return eligible.first { $0.name == last }?.name ?? eligible.first?.name
    }
}
