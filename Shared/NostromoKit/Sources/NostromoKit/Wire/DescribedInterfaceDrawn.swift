// NostromoKit — DescribedInterfaceDrawn.swift
//
// A renderer's report that it drew a pane's described interface: which version, and how many errors the
// renderer counted for it (a count, never text). Mirrors `ClientMsg::DescribedInterfaceDrawn` in
// `src/ipc/protocol.rs`; golden frame `tests/fixtures/a2ui/client-described-interface-drawn.json`.
// The daemon refuses a report silently (unknown pane, sensitive focus, rate limit), so the sender never
// waits for an answer.

import Foundation

public struct ClientDescribedInterfaceDrawn: Encodable, Equatable, Sendable {
    public let type_ = "described_interface_drawn"
    public let tag: String
    public let paneId: String
    /// Names this renderer among the device's windows. Letters, digits and `. _ : -`, at most 64.
    public let windowId: String
    public let version: UInt64
    public let errors: Int

    public init(tag: String, paneId: String, windowId: String, version: UInt64, errors: Int) {
        self.tag = tag
        self.paneId = paneId
        self.windowId = windowId
        self.version = version
        self.errors = errors
    }

    enum CodingKeys: String, CodingKey {
        case type_ = "type"
        case tag
        case paneId = "pane_id"
        case windowId = "window_id"
        case version
        case errors
    }
}
