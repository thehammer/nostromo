#if !os(tvOS)
// `DaemonStore` is not compiled for tvOS.
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — DaemonStore+Changes.swift
//
// What the Changes tab reads from the store: one list from every Mac's frame, and where tapping an owner
// goes. Read only.

import Foundation

/// Where tapping an owner leads.
public enum ChangesOwnerTap: Equatable, Sendable {
    /// `host` is nil for the paired Mac.
    case open(host: String?, tag: String)
    case gone(String)
}

extension DaemonStore {

    /// The Changes tab as of `now`. `primaryName` is what the app calls the paired Mac, so that it is
    /// never listed a second time as a satellite.
    public func changesScreen(primaryName: String, now: Date, timeZone: TimeZone) -> ChangesScreenModel {
        // A quiet reconnect still looks connected, as everywhere else.
        let live = connected || isReconnectingQuietly
        let paired = ChangesSource(name: ChangesSource.pairedName, routeHost: nil, isWork: false,
                                   connected: live, state: changesStates[""])
        let satellites = Set(hostRoster.records.keys).union(changesStates.keys)
            .subtracting(["", primaryName, client.primaryHostName ?? ""])
            .sorted()
            .map { name -> ChangesSource in
                // A Mac the roster does not know is not connected.
                let record = hostRoster.records[name]
                return ChangesSource(name: name, routeHost: name, isWork: record?.egress == .work,
                                     connected: live && record?.connected == true, state: changesStates[name])
            }
        return ChangesPresentation.screen(
            sources: [paired] + satellites, linkLive: live, primarySupported: changesSupported,
            look: changesLook, now: now, timeZone: timeZone)
    }

    /// The chat is opened only when the owner's Mac still lists the session.
    public func changesOwnerTap(_ target: ChangesOwnerTarget) -> ChangesOwnerTap {
        let listed: Bool
        if let host = target.host {
            listed = hostedFocuses[host]?.contains { $0.tag == target.tag } ?? false
        } else {
            listed = focuses[target.tag] != nil
        }
        return listed
            ? .open(host: target.host, tag: target.tag)
            : .gone("That session is no longer on \(target.host ?? ChangesSource.pairedName)")
    }
}
#endif
