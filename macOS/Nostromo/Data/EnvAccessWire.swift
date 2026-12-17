import Foundation

// Codable mirrors of the environment-access wire (`src/ipc/protocol.rs`, "environment access (G2)";
// `docs/environment-access.md`). Nothing here imports AppKit: it compiles into the test target too.
//
// Only closed facts exist in these types: ids, classes, access, labels, TTLs, launcher names and
// timestamps. The daemon never sends a command, query, path, host, account id or SSO URL on this wire,
// and no type here has a field that could hold one, so no view can show one. `EnvAccessWireTests`
// enumerates every decoded key to keep it that way.
//
// `class` and `access` stay raw strings on purpose: a value this app does not know must reach the
// confirm path as a value it can refuse (answering Deny), not as a decode failure that drops the frame
// and leaves the daemon waiting.

// MARK: - Daemon -> client frames

/// `env_tunnel_confirm_request`: a production tunnel, a staging write tunnel, or a staging read tunnel
/// without a read-only database user, waiting for a person's click.
///
/// Every key is required (`focus_tag` may be `null`, but must be there): a frame that leaves one out is
/// not a request this app can show truthfully, and `EnvTunnelConfirmFrame` turns it into a Deny.
struct EnvTunnelConfirmRequest: Decodable, Equatable {
    let requestId: String
    let tunnelId: String
    /// `staging` or `production` (anything else is refused by the sheet).
    let envClass: String
    /// `read` or `write` (anything else is refused by the sheet).
    let access: String
    /// The policy's label for what the tunnel reaches ("portal database").
    let hostClass: String
    /// The launcher's name from the policy.
    let launcher: String
    let ttlSecs: Int
    /// The agent session the daemon attributed the request to; nil when it is not a Nostromo session.
    let focusTag: String?
    let expiresAt: String

    enum CodingKeys: String, CodingKey, CaseIterable {
        case requestId = "request_id", tunnelId = "tunnel_id", envClass = "class", access
        case hostClass = "host_class", launcher
        case ttlSecs = "ttl_secs", focusTag = "focus_tag", expiresAt = "expires_at"
    }

    init(requestId: String, tunnelId: String, envClass: String, access: String, hostClass: String,
         launcher: String, ttlSecs: Int, focusTag: String?, expiresAt: String) {
        self.requestId = requestId
        self.tunnelId = tunnelId
        self.envClass = envClass
        self.access = access
        self.hostClass = hostClass
        self.launcher = launcher
        self.ttlSecs = ttlSecs
        self.focusTag = focusTag
        self.expiresAt = expiresAt
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        requestId = try c.decode(String.self, forKey: .requestId)
        tunnelId = try c.decode(String.self, forKey: .tunnelId)
        envClass = try c.decode(String.self, forKey: .envClass)
        access = try c.decode(String.self, forKey: .access)
        hostClass = try c.decode(String.self, forKey: .hostClass)
        launcher = try c.decode(String.self, forKey: .launcher)
        ttlSecs = try c.decode(Int.self, forKey: .ttlSecs)
        guard c.contains(.focusTag) else {
            throw DecodingError.keyNotFound(CodingKeys.focusTag, .init(
                codingPath: c.codingPath, debugDescription: "focus_tag must be present (null when there is no focus)"))
        }
        focusTag = try c.decodeIfPresent(String.self, forKey: .focusTag)
        expiresAt = try c.decode(String.self, forKey: .expiresAt)
    }
}

/// What a `env_tunnel_confirm_request` frame is to this app. A frame that does not decode in full but
/// names its request is still answered (Deny): the daemon is waiting on it.
enum EnvTunnelConfirmFrame: Equatable {
    case request(EnvTunnelConfirmRequest)
    /// A frame with a `request_id` and something wrong or missing besides.
    case malformed(requestId: String)

    /// Nil when the frame names no request at all (there is nothing to answer).
    static func decode(raw: Data, using decoder: JSONDecoder = JSONDecoder()) -> EnvTunnelConfirmFrame? {
        if let request = try? decoder.decode(EnvTunnelConfirmRequest.self, from: raw) {
            return .request(request)
        }
        struct IdOnly: Decodable { let requestId: String
            enum CodingKeys: String, CodingKey { case requestId = "request_id" }
        }
        if let named = try? decoder.decode(IdOnly.self, from: raw) {
            return .malformed(requestId: named.requestId)
        }
        return nil
    }
}

/// `env_tunnel_resolved`: how a confirm request ended (`approved`, `denied`, `timed_out`,
/// `operator_gone` or `requester_gone`). The sheet closes.
struct EnvTunnelResolved: Decodable, Equatable {
    let requestId: String
    let outcome: String

    enum CodingKeys: String, CodingKey, CaseIterable {
        case requestId = "request_id", outcome
    }
}

/// `env_tunnel_unsanctioned` (G2w): the process watcher found an AWS session or task started outside the
/// tunnel broker. `action` is `killed` (it stopped it) or `seen` (it only noticed). `kind` names what it
/// matched (`session_manager_plugin`, `ssm_start_session`, `ecs_execute_command`, `ecs_run_task`); the
/// banner does not use it, and the daemon sends no pid, command line, path or host with it. `focusTag` is
/// the agent session it was tied to, null when none.
struct EnvTunnelUnsanctioned: Decodable, Equatable {
    let kind: String
    let focusTag: String?
    let action: String

    enum CodingKeys: String, CodingKey, CaseIterable {
        case kind, focusTag = "focus_tag", action
    }

    /// What the app shows. Anything but `killed` is worded as "seen": the banner never claims a session
    /// was stopped unless the daemon said it stopped one.
    var notice: EnvTunnelNotice {
        EnvTunnelNotice(kind: action == "killed" ? .killed : .seen, focusTag: focusTag)
    }
}

/// `env_tunnel_opened`: the reply to an open, to the asker alone (the CLI). Mirrored for completeness.
struct EnvTunnelOpened: Decodable, Equatable {
    let tunnelId: String
    let port: Int
    let expiresAt: String

    enum CodingKeys: String, CodingKey, CaseIterable {
        case tunnelId = "tunnel_id", port, expiresAt = "expires_at"
    }
}

/// `env_tunnel_refused`: `code` is one of a closed set (`docs/environment-access.md`).
struct EnvTunnelRefused: Decodable, Equatable {
    let code: String

    enum CodingKeys: String, CodingKey, CaseIterable { case code }
}

/// One open tunnel in `env_tunnel_list`.
struct EnvTunnelListEntry: Decodable, Equatable {
    let tunnelId: String
    let envClass: String
    let access: String
    let hostClass: String
    let port: Int
    let expiresAt: String

    enum CodingKeys: String, CodingKey, CaseIterable {
        case tunnelId = "tunnel_id", envClass = "class", access
        case hostClass = "host_class", port, expiresAt = "expires_at"
    }
}

/// `env_tunnel_list`: the tunnels open now.
struct EnvTunnelList: Decodable, Equatable {
    let tunnels: [EnvTunnelListEntry]

    enum CodingKeys: String, CodingKey, CaseIterable { case tunnels }
}

/// One tunnel in an `env_policy_preview`.
struct EnvPolicyPreviewTunnel: Decodable, Equatable {
    let id: String
    let envClass: String
    let access: String
    let hostClass: String
    let ttlSecs: Int

    enum CodingKeys: String, CodingKey, CaseIterable {
        case id, envClass = "class", access, hostClass = "host_class", ttlSecs = "ttl_secs"
    }
}

/// One launcher in an `env_policy_preview`. `hashChanged`: its pin differs from the loaded policy's
/// (or it is new), shown as "script changed".
struct EnvPolicyPreviewLauncher: Decodable, Equatable {
    let name: String
    let tunnels: [String]
    let hashChanged: Bool

    enum CodingKeys: String, CodingKey, CaseIterable {
        case name, tunnels, hashChanged = "hash_changed"
    }
}

/// `env_policy_preview`: what loading the policy file on disk now would load. `state` is `loaded`,
/// `absent` or `rejected` (with `reason`).
struct EnvPolicyPreview: Decodable, Equatable {
    let previewId: String
    let state: String
    let reason: String?
    let tunnels: [EnvPolicyPreviewTunnel]
    let launchers: [EnvPolicyPreviewLauncher]

    enum CodingKeys: String, CodingKey, CaseIterable {
        case previewId = "preview_id", state, reason, tunnels, launchers
    }
}

/// `env_policy_state`: the policy the daemon holds, the reply to a reload confirm. `refused`
/// (`preview_unknown`, `preview_expired`, `preview_stale`) says why a confirm changed nothing.
struct EnvPolicyState: Decodable, Equatable {
    let state: String
    let reason: String?
    let refused: String?

    enum CodingKeys: String, CodingKey, CaseIterable { case state, reason, refused }
}

// MARK: - Client -> daemon frames

/// Every environment-access frame this app can send. The Mac sends the answer, the reload preview and
/// the reload confirm; the other three are the CLI's (`nostromo tunnel ...`) and are here so the
/// encoder is checked against every client fixture.
enum EnvAccessClientMessage: Equatable {
    case confirmAnswer(requestId: String, approve: Bool)
    case policyReloadPreview
    case policyReloadConfirm(previewId: String)
    case tunnelOpen(tunnelId: String)
    case tunnelClose(tunnelId: String)
    case tunnelList

    var wireType: String {
        switch self {
        case .confirmAnswer:        return "env_tunnel_confirm_answer"
        case .policyReloadPreview:  return "env_policy_reload_preview"
        case .policyReloadConfirm:  return "env_policy_reload_confirm"
        case .tunnelOpen:           return "env_tunnel_open"
        case .tunnelClose:          return "env_tunnel_close"
        case .tunnelList:           return "env_tunnel_list"
        }
    }

    /// The frame body as a JSON object (what is encoded to the socket).
    var jsonObject: [String: Any] {
        var o: [String: Any] = ["type": wireType]
        switch self {
        case .confirmAnswer(let requestId, let approve):
            o["request_id"] = requestId
            o["approve"] = approve
        case .policyReloadConfirm(let previewId):
            o["preview_id"] = previewId
        case .tunnelOpen(let tunnelId), .tunnelClose(let tunnelId):
            o["tunnel_id"] = tunnelId
        case .policyReloadPreview, .tunnelList:
            break
        }
        return o
    }

    func encoded() -> Data? {
        try? JSONSerialization.data(withJSONObject: jsonObject, options: [.sortedKeys])
    }
}
