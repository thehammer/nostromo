#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — SendChooser.swift
//
// What the "Send this screen" chooser shows, as one pure answer: a loading line while the session
// lists are being asked for, the destinations (the chat he was in first and preselected), or ONE plain
// reason there is nothing to pick. Pure: no UIKit, no clock (the caller says whether a refresh is
// still pending), nothing sent.

import Foundation

/// Why the chooser has nothing to offer. Closed: one plain line each.
public enum SendChooserEmptyReason: Equatable, Sendable {
    /// This device does not hold Act (sending is locked).
    case sendingLocked
    /// No personal Mac is connected.
    case noPersonalMac
    /// The primary does not list the picture feature yet.
    case primaryTakesNoPictures
    /// A personal Mac is connected, but none has a running session.
    case noSessionRunning

    public var words: String {
        switch self {
        case .sendingLocked: return ScreenshotOfferCopy.sendingLocked
        case .noPersonalMac: return ScreenshotOfferCopy.noPersonalMac
        case .primaryTakesNoPictures: return ScreenshotOfferCopy.primaryTakesNoPictures
        case .noSessionRunning: return ScreenshotOfferCopy.noSessions
        }
    }
}

public enum SendChooserState: Equatable, Sendable {
    /// Nothing listed yet and the lists were just asked for.
    case loading
    case destinations([SendDestination], preselected: SendDestination?)
    case empty(SendChooserEmptyReason)
}

public enum SendChooser {
    /// How long, after the chooser opens, an empty list is taken to be "still coming".
    public static let loadingBound: TimeInterval = 3

    /// The first reason that applies, in this order: locked, no personal Mac, the primary lists no
    /// pictures, else no session is running.
    public static func emptyReason(canAct: Bool, primaryServesImages: Bool,
                                   hosts: [HostEntry]) -> SendChooserEmptyReason {
        if !canAct { return .sendingLocked }
        if !hosts.contains(where: { !$0.isPrimary && $0.egress == .personal && $0.connected }) {
            return .noPersonalMac
        }
        if !primaryServesImages { return .primaryTakesNoPictures }
        return .noSessionRunning
    }

    /// Whether the handshake and the host list have not both arrived yet: the facts behind "no personal
    /// Mac" and "the primary takes no pictures" are not in.
    public static func isSettling(connection: ConnectionState, hostListReceived: Bool) -> Bool {
        connection == .connecting || !hostListReceived
    }

    /// The chat that was on screen, as a destination, when it qualifies: the SAME rule as the composer's
    /// "This screen" button (`PictureRules.offersAttach`), on a personal host that is connected, while
    /// this device holds Act and the primary serves pictures. Nil otherwise (a work host's chat, a
    /// built-in, or nothing was on screen).
    public static func onScreenChat(shown: SendTarget?, label: String?, isBuiltIn: Bool = false, host: HostEntry?, canAct: Bool,
                                    primaryServesImages: Bool,
                                    attach: HostedChatActions.AttachAvailability) -> SendDestination? {
        guard let shown, !isBuiltIn, canAct, primaryServesImages, let host, !host.isPrimary, host.connected,
              host.name == shown.host,
              PictureRules.offersAttach(hostEgress: host.egress, attach: attach) else { return nil }
        return SendDestination(host: shown.host, tag: shown.tag, label: label ?? shown.tag)
    }

    /// The on-screen chat first (whether or not the lists hold it yet), then `listed` in its order.
    public static func destinations(listed: [SendDestination], onScreen: SendDestination?) -> [SendDestination] {
        guard let onScreen else { return listed }
        return [onScreen] + listed.filter { $0.target != onScreen.target }
    }

    /// The selection after the list changed under it: kept while it is still listed, otherwise the
    /// default rule's pick (nil when there is none, which leaves Continue off).
    public static func reconciledSelection(_ selection: SendDestination.ID?, in state: SendChooserState) -> SendDestination.ID? {
        guard case .destinations(let all, let preselected) = state else { return nil }
        if let selection, all.contains(where: { $0.id == selection }) { return selection }
        return preselected?.id
    }

    /// The chooser's one answer. `refreshing` is true while the lists were just asked for and the bound
    /// has not passed.
    public static func state(listed: [SendDestination], onScreen: SendDestination?, lastSent: SendTarget?, openChat: SendTarget? = nil,
                             refreshing: Bool, settling: Bool = false,
                             reason: SendChooserEmptyReason) -> SendChooserState {
        let all = destinations(listed: listed, onScreen: onScreen)
        if all.isEmpty {
            // "No session running" waits on the lists; "no personal Mac" and "no pictures yet" wait on the
            // handshake and the host list (`settling`). Neither is stated before its facts are in.
            let waiting = refreshing && (reason == .noSessionRunning
                || (settling && (reason == .noPersonalMac || reason == .primaryTakesNoPictures)))
            return waiting ? .loading : .empty(reason)
        }
        let preselected = onScreen ?? SendDestinations.defaultDestination(in: all, lastSent: lastSent, openChat: openChat)
        return .destinations(all, preselected: preselected)
    }
}
#endif
