// NostromoKit — DeviceUnpairer.swift
//
// Asks a server to forget this device: a short authenticated socket, `Hello`, the `Welcome`, a narrow
// `Subscribe` (the daemon hangs up on a connection whose second frame is anything else), then
// `DeviceUnpairSelf`, and wait for `DeviceUnpaired`. Used by Settings → Un-pair and by pairing with a
// different server (D6). The caller decides what to do about "no": an unreachable server just means
// its entry goes stale until the operator revokes it from the Devices list. A pinned credential goes
// over `wss://` with its pin only, and only with its current token (never a rotation's previous one).

import Foundation

public enum DeviceUnpairer {

    /// Returns `true` only if the server answered `DeviceUnpaired` within `timeout`.
    public static func unpair(host: String, port: UInt16, credential: DeviceCredential,
                              timeout: TimeInterval = 5) async -> Bool {
        guard let channel = try? WebSocketChannel(host: host, port: port, bearer: credential.token,
                                                  pin: credential.serverPin) else { return false }
        defer { channel.cancel() }
        channel.resume()
        do {
            return try await withDeadline(timeout) {
                let encoder = JSONEncoder()
                try await channel.send(try encoder.encode(ClientHello(clientId: UUID().uuidString, protocolVersion: 4)))
                var requested = false
                while true {
                    switch ServerMsg.decode(from: try await channel.receive()) {
                    case .welcome where !requested:
                        requested = true
                        try await channel.send(try encoder.encode(ClientSubscribe.oneShot))
                        try await channel.send(try encoder.encode(ClientDeviceUnpairSelf()))
                    case .deviceUnpaired: return true
                    case .unauthorized: return false
                    default: continue
                    }
                }
            }
        } catch {
            return false
        }
    }
}
